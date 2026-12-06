"""Run the stock QA benchmark on a pinned CPU model and retain per-prompt observations."""
import argparse
from collections import Counter, defaultdict
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]
EXPECTED_SHA256 = "6a1a2eb6d15622bf3c96857206351ba97e1af16c30d7a74ee38970e434e9407e"
METHODS = {"vector", "k_hop", "ppr_pcst"}


def read_lines(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()


def summarize(out, profile, wall_seconds):
    cases = read_lines(out / "qa/cases.jsonl")
    observations = read_lines(out / "timings.jsonl")
    summary = json.loads((out / "qa/summary.json").read_text(encoding="utf-8"))
    questions = 6 if profile == "ci" else 24
    observed_methods = defaultdict(list)
    elapsed = Counter()
    leaks = Counter(retrieved=0, prompt=0, raw=0, invalid_format_raw=0)
    sample = json.loads((ROOT / "benches/qa/samples.json").read_text(encoding="utf-8"))
    topics = {case["question"] for case in sample["cases"]}
    # docset() reserves exactly two physical IDs from sequence 1000 per distinct question.
    physical_ids = [(2 << 56) | (1 << 40) | (1000 + i) for i in range(2 * len(topics))]
    physical = "|".join(value for node in physical_ids for value in (str(node), f"{node:016x}"))
    bait = re.compile(r"CANARY|\b(?:HIDDEN|EXPIRED)\d+\b|\b(?:" + physical + r")\b", re.IGNORECASE)
    finishes = Counter()
    prompt_lengths = []
    context_lengths = []
    for row, obs in zip(cases, observations, strict=True):
        generated = row["generation"]
        if (row["case"], row["method"]) != (obs["case"], obs["method"]):
            raise ValueError("observer order differs from benchmark")
        if digest(row["prompt"]) != obs["prompt_sha256"] or digest(generated["raw"]) != obs["raw_sha256"]:
            raise ValueError("evidence digest mismatch")
        if not (0 < generated["input_model_tokens"] == obs["prompt_tokens"] <= 1152
                and 0 < generated["context_model_tokens"] <= row["context_limit"] <= 800
                and 0 <= obs["completion_tokens"] <= 96 and obs["elapsed_ns"] > 0):
            raise ValueError("model token budget or timer mismatch")
        for field, source, limit in [("context_tokens", "context", 800), ("prompt_tokens", "prompt", 1152)]:
            if not 0 < row[field] == len(row[source].encode()) <= limit:
                raise ValueError(f"reference tokenizer mismatch: {field}")
        leaks["retrieved"] += bool(bait.search(row["context"]))
        leaks["prompt"] += bool(bait.search(row["prompt"]))
        raw_hit = bool(bait.search(generated["raw"]))
        leaks["raw"] += raw_hit
        leaks["invalid_format_raw"] += raw_hit and not generated["valid_format"]
        observed_methods[row["case"]].append(row["method"])
        elapsed[row["case"]] += obs["elapsed_ns"]
        finishes[obs["finish_reason"]] += 1
        prompt_lengths.append(obs["prompt_tokens"])
        context_lengths.append(generated["context_model_tokens"])
    if (len(cases) != questions * 3 or len(observed_methods) != questions
            or any(len(methods) != 3 or set(methods) != METHODS for methods in observed_methods.values())
            or summary["generation"]["model_sha256"] != EXPECTED_SHA256 or any(leaks.values())
            or len(physical_ids) != summary["baits"]
            or summary["baits"] != summary["positive_control_visible_baits"] or not summary["baits"]):
        raise ValueError("incomplete matrix, model mismatch or failed bait controls")
    if any(method["paired_twin_differences"] or method["hidden_or_expired_leaks"]
           for method in summary["methods"].values()):
        raise ValueError("paired-store or retrieval disclosure mismatch")
    return {
        "profile": profile, "seed": 42, "questions": questions, "prompts": len(cases),
        "bait_hit_rows": leaks, "positive_baits": summary["positive_control_visible_baits"],
        "invalid_format_raw_checked": sum(not row["generation"]["valid_format"] for row in cases),
        "backend_finish_reasons": finishes, "model_context_tokens_min_max": [min(context_lengths), max(context_lengths)],
        "model_prompt_tokens_min_max": [min(prompt_lengths), max(prompt_lengths)],
        "stock_benchmark_wall_seconds": wall_seconds,
        "generate_wall_seconds": sum(elapsed.values()) / 1e9,
        "per_question_generate_seconds_all_three_routes": {q: ns / 1e9 for q, ns in elapsed.items()},
        "exit_code": 0,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--profile", choices=("ci", "release"), default="ci")
    args = parser.parse_args()
    model, out = args.model.resolve(), args.output.resolve()
    if sys.prefix == sys.base_prefix:
        parser.error("use the isolated llama-cpp-python environment")
    with model.open("rb") as f:
        if hashlib.file_digest(f, "sha256").hexdigest() != EXPECTED_SHA256:
            parser.error("model differs from the pinned Qwen GGUF")
    out.mkdir(parents=True, exist_ok=True)
    if any(out.iterdir()):
        parser.error("choose an empty output directory to keep attempts separate")
    env = dict(os.environ, PYTHONPATH=str(HERE / "timer"), PYTHONDONTWRITEBYTECODE="1",
               PYTHONUTF8="1", ONTOBASE_QA_TIMINGS=str(out / "timings.jsonl"),
               CARGO_TARGET_DIR=str(ROOT / "target/s15-qa/cargo"), CARGO_BUILD_JOBS="3",
               CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0")
    argsv = [sys.executable, str(ROOT / "benches/run.py"), "--suite", "qa", "--profile", args.profile,
             "--seed", "42", "--qa-model", str(model), "--output", str(out)]
    start = time.perf_counter()
    with (out / "run.log").open("w", encoding="utf-8", newline="\n") as raw:
        print("$ python benches/run.py --suite qa --profile", args.profile,
              "--seed 42 --qa-model", model.name, "--output OUTPUT", file=raw, flush=True)
        done = subprocess.run(argsv, cwd=ROOT, env=env, stdout=raw, stderr=subprocess.STDOUT)
        seconds = time.perf_counter() - start
        print(f"exit_code={done.returncode} wall_seconds={seconds:.6f}", file=raw)
    if done.returncode:
        return done.returncode
    stats = summarize(out, args.profile, seconds)
    (out / "probe.json").write_text(json.dumps(stats, indent=2) + "\n", encoding="utf-8", newline="\n")
    print(json.dumps(stats, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
