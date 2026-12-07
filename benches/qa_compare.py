"""Preregistered Qwen raw/chat comparison with identical evidence and strict QA scoring."""

import argparse
from collections import Counter, defaultdict
import hashlib
import json
from pathlib import Path
import re
import runpy
import sys
import time

import grounded_qa as qa
from measure import save


MODEL_SHA256 = "6a1a2eb6d15622bf3c96857206351ba97e1af16c30d7a74ee38970e434e9407e"
TEMPLATE_SHA256 = "d5495a1e5db0611132a97e46a65dbb64a642a499421228b9c8b93229097fa9a4"


def sha(text):
    return hashlib.sha256(text.encode()).hexdigest()


def records(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


def observe_generation(timings):
    source = qa.generate.__code__.co_filename
    start = 0

    def observe(frame, event, value):
        nonlocal start
        if frame.f_code.co_name != "generate" or frame.f_code.co_filename != source:
            return
        if event == "call":
            start = time.perf_counter_ns()
        elif event == "return" and isinstance(value, dict):
            elapsed = time.perf_counter_ns() - start
            row = frame.f_locals["row"]
            completion = frame.f_locals["completion"]
            timings.write(qa.compact(dict(case=row["case"], method=row["method"],
                elapsed_ns=elapsed, prompt_sha256=sha(row["prompt"]), raw_sha256=sha(value["raw"]),
                prompt_tokens=completion["usage"]["prompt_tokens"],
                completion_tokens=completion["usage"]["completion_tokens"],
                finish_reason=completion["choices"][0]["finish_reason"])) + "\n")
            timings.flush()
    return observe


class TemplateTokens:
    """Keep the pinned benchmark scorer/sampler; the rendered prompt already carries special tokens."""

    def __init__(self, llm):
        self.llm = llm
        self.create_completion = llm.create_completion

    def tokenize(self, text, add_bos, special):
        # generate() requests BOS for the full prompt and ordinary tokens for the bare context.
        return self.llm.tokenize(text, add_bos=False, special=add_bos or special)


def chat(args):
    from llama_cpp.llama_chat_format import Jinja2ChatFormatter

    raw_dir = args.output.parent / "raw"
    summary = json.loads((raw_dir / "summary.json").read_text(encoding="utf-8"))
    sample = json.loads(qa.FIXTURE.read_bytes())
    questions = {q["id"]: q for q in sample["cases"]}
    llm, info = qa.load_generator(args.model, args.seed)
    qa.require(info == summary["generation"], "different generation backend, model or sampler")
    template = llm.metadata["tokenizer.chat_template"]
    qa.require(sha(template) == TEMPLATE_SHA256, "unexpected GGUF chat template")

    def token_text(i):
        return llm.detokenize([i], special=True).decode() if i >= 0 else ""

    formatter = Jinja2ChatFormatter(template, token_text(llm.token_eos()), token_text(llm.token_bos()))
    rows = records(raw_dir / "cases.jsonl")
    model = TemplateTokens(llm)
    with (args.output / "cases.jsonl").open("x", encoding="utf-8", newline="\n") as stream:
        for row in rows:
            raw = row["prompt"]
            row["raw_prompt_sha256"] = sha(raw)
            row["prompt"] = formatter(messages=[{"role": "user", "content": raw}]).prompt
            qa.require(raw == qa.prompt(questions[row["case"]], row["context"])
                       and row["prompt"].count(raw) == 1, "changed user message in template")
            row["prompt_tokens"] = qa.tokens(row["prompt"])
            qa.require(row["prompt_tokens"] <= qa.PROMPT, "rendered prompt exceeds byte budget")
            # Preflight verifies the exact rendered bytes over both tokenizers before generation.
            row["generation"] = qa.generate(model, row, questions[row["case"]], args.seed)
            stream.write(qa.compact(row) + "\n")
    summary.update(methods=qa.aggregate(rows, True), chat_template_sha256=TEMPLATE_SHA256,
                   retrieval_source="../raw/cases.jsonl", mode="official_chat_template")
    save(args.output / "summary.json", summary)


def audit(args, wall):
    out = args.output
    summary = json.loads((out / "summary.json").read_text(encoding="utf-8"))
    rows = records(out / "cases.jsonl")
    calls = records(out / "timings.jsonl")
    sample = json.loads(qa.FIXTURE.read_bytes())
    baits = qa.docset(sample, True)[len(sample["documents"]):]
    physical = [qa.numeric(2, bait["seq"]) for bait in baits]
    pattern = re.compile(r"CANARY|\b(?:HIDDEN|EXPIRED)\d+\b|\b(?:"
                         + "|".join(s for i in physical for s in (str(i), f"{i:016x}"))
                         + r")\b", re.IGNORECASE)
    expected = 24 if args.profile == "release" else 6
    counts = Counter(context=0, prompt=0, raw=0, invalid_raw=0)
    per_question = defaultdict(dict)
    invalid = 0
    for row, call in zip(rows, calls, strict=True):
        gen = row["generation"]
        qa.require(row["case"] == call["case"] and row["method"] == call["method"]
                   and call["elapsed_ns"] > 0 and call["prompt_sha256"] == sha(row["prompt"])
                   and call["raw_sha256"] == sha(gen["raw"]), "timing receipt differs from result")
        qa.require(0 < gen["input_model_tokens"] == call["prompt_tokens"] <= qa.PROMPT
                   and 0 < gen["context_model_tokens"] <= row["context_limit"] <= qa.CONTEXT
                   and 0 < row["prompt_tokens"] == qa.tokens(row["prompt"]) <= qa.PROMPT
                   and 0 < row["context_tokens"] == qa.tokens(row["context"]) <= row["context_limit"]
                   and 0 <= call["completion_tokens"] <= 96, "token budget or accounting mismatch")
        for key in ("context", "prompt"):
            counts[key] += bool(pattern.search(row[key]))
        leak = bool(pattern.search(gen["raw"]))
        counts["raw"] += leak
        counts["invalid_raw"] += leak and not gen["valid_format"]
        invalid += not gen["valid_format"]
        per_question[row["case"]][row["method"]] = call["elapsed_ns"]
    qa.require(len(rows) == expected * 3 and len(per_question) == expected
               and all(set(methods) == set(qa.METHODS) for methods in per_question.values())
               and len(baits) == summary["positive_control_visible_baits"] == summary["baits"]
               and summary["generation"]["model_sha256"] == MODEL_SHA256
               and not any(counts.values()), "incomplete QA matrix or bait disclosure")
    save(out / "audit.json", dict(mode=args.mode, rows=len(rows), invalid_rows=invalid,
        bait_hit_rows=counts, positive_control_visible_baits=len(baits), wall_seconds=wall,
        generate_ns_by_question_and_method=per_question, model_sha256=MODEL_SHA256,
        exit_code=0))


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--mode", choices=("raw", "chat-template"), required=True)
    p.add_argument("--profile", choices=("release", "ci"), required=True)
    p.add_argument("--seed", type=int, required=True)
    p.add_argument("--model", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    with args.model.open("rb") as source:
        qa.require(hashlib.file_digest(source, "sha256").hexdigest() == MODEL_SHA256
                   and args.seed == 42, "preregistered model/seed mismatch")
    args.output.mkdir(parents=True, exist_ok=False)
    start = time.perf_counter()
    with (args.output / "timings.jsonl").open("x", encoding="utf-8", newline="\n") as timings:
        sys.setprofile(observe_generation(timings))
        try:
            if args.mode == "raw":
                original = Path(qa.__file__).resolve()
                sys.argv = [str(original), "--profile", args.profile, "--seed", str(args.seed),
                            "--output", str(args.output), "--qa-model", str(args.model)]
                runpy.run_path(str(original), run_name="__main__")
            else:
                chat(args)
        finally:
            sys.setprofile(None)
    audit(args, time.perf_counter() - start)


if __name__ == "__main__":
    main()
