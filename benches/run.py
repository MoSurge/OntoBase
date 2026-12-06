"""Run reproducible OntoBase evaluations against the local Rust engine."""

import argparse
import csv
import gzip
import json
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

from measure import ROOT, environment, executable, measured_test, save, source_digest
import phase1


def quantile(sorted_values, p):
    """Nearest rank, consistent with the ANN latency measurements."""
    return sorted_values[math.ceil(p * len(sorted_values)) - 1]


def json_lines(path, rows):
    with path.open("w", encoding="utf-8", newline="\n") as stream:
        for row in rows:
            stream.write(json.dumps(row, separators=(",", ":"), allow_nan=False) + "\n")


def metrics(line):
    pairs = re.findall(r"([\w@/%]+)=([^ ]+)", line)
    values = {}
    for key, value in pairs:
        try:
            values[key] = int(value)
        except ValueError:
            try:
                values[key] = float(value)
            except ValueError:
                values[key] = value
    return values


def reasoner(profile, output, env):
    release = profile == "release"
    name = "provenance_100k_edits" if release else "provenance_ci_edits"
    seeds, steps = (100, 1000) if release else (4, 64)
    binary = executable("ontobase-reasoner", ["--test", "provenance_differential"], output)
    latency = []
    fields = ("seed,family,step,rng_word,slot,new_q_eighths,new_policy_mask,new_short,"
              "apply_ns,authorized_proofs,differences")
    with tempfile.TemporaryDirectory(dir=output) as temp:
        raw, process = measured_test(binary, name, output / "test.log",
                                     {**env, "ONTOBASE_BENCH_CASES": temp}, ignored=True)
        files = sorted(Path(temp).glob("*.csv"))
        if len(files) != seeds:
            raise ValueError("missing trajectory evidence")
        with (output / "edits.csv.gz").open("wb") as dest:
            with gzip.GzipFile(fileobj=dest, mode="wb", mtime=0) as zipped:
                zipped.write((fields + "\n").encode())
                for index, path in enumerate(files):
                    with path.open(newline="", encoding="utf-8") as stream:
                        rows = list(csv.DictReader(stream, fieldnames=fields.split(",")))
                    if len(rows) != steps or any(int(r["step"]) != i or r["differences"] != "0"
                                                 for i, r in enumerate(rows)):
                        raise ValueError(f"incomplete or divergent trajectory {index}")
                    latency.extend(int(r["apply_ns"]) for r in rows)
                    with path.open("rb") as source:
                        shutil.copyfileobj(source, zipped)
    latency.sort()
    families = [metrics(line) for line in raw.splitlines() if line.startswith("family=")]
    if len(families) != 2 or sum(f["verified_edits"] for f in families) != len(latency):
        raise ValueError("missing family results")
    return {"edits": len(latency), "seeds": seeds, "steps_per_seed": steps, "differences": 0,
            "apply_latency_ns": {f"p{q}": quantile(latency, q / 100) for q in (50, 95, 99)},
            "families": families, "process": process,
            "oracle": "Exhaustive vertex-simple authorized proofs from the surviving source graph"
                      " after every edit, 4 heads x 2 time slices x 3 roles",
            "cases": "edits.csv.gz"}


def ann(profile, output, env):
    release = profile == "release"
    name = "filtered_recall_1m_1024d" if release else "filtered_recall_10k_128d"
    binary = executable("ontobase-segment", ["--lib"], output)
    raw, process = measured_test(binary, "vector::tests::recall_tests::" + name,
                                 output / "test.log", env, ignored=release)
    rates = [metrics(line) for line in raw.splitlines() if line.startswith("sigma=")]
    pattern = re.compile(r"^vector_case sigma_per_mille=(\d+) query=(\d+) truth=(\[.*?\]) "
                         r"actual=(\[.*?\]) scored=(\d+) visible=(\d+) ann_ns=(\d+) scan_ns=(\d+)$")
    cases = []
    for match in map(pattern.fullmatch, raw.splitlines()):
        if match:
            rate, q, gold, got, scored, visible, ann_ns, scan_ns = match.groups()
            truth, actual = json.loads(gold), json.loads(got)
            hits = len(set(truth) & set(actual))
            cases.append({"sigma_per_mille": int(rate), "query": int(q), "truth": truth,
                          "actual": actual, "recall_at_10": hits / 10, "scored": int(scored),
                          "visible": int(visible), "ann_ns": int(ann_ns), "scan_ns": int(scan_ns)})
    expected_rates = {5, 10, 50, 250} if release else {5, 10, 50, 250, 500}
    queries = 16 if release else 4
    keys = {(r["sigma_per_mille"], r["query"]) for r in cases}
    if keys != {(rate, q) for rate in expected_rates for q in range(queries)} or len(keys) != len(cases):
        raise ValueError("incomplete ANN query receipts")
    if len(rates) != len(expected_rates) or any(r["recall@10"] < .98 for r in rates):
        raise ValueError("filtered recall below .98")
    if release and any(r["scored"] / r["visible"] >= .15 for r in rates if r["sigma"] in {"5.0%", "25.0%"}):
        raise ValueError("ANN scored too many visible rows")
    json_lines(output / "queries.jsonl", cases)
    return {"rows": 1_000_000 if release else 10_000, "dim": 1024 if release else 128,
            "bits": 4, "queries": queries, "process": process, "rates": rates,
            "oracle": "Independent exhaustive squared L2 on original f32 values (f64 accumulation)",
            "distribution": "64 topics; rank-6 topic-specific affine subspace, uniform residual",
            "cases": "queries.jsonl"}


def recovery(profile, output, env):
    library = executable("ontobase-storage-local", ["--lib"], output)
    raw, wal_process = measured_test(library, "recovery_tests::action_wal_cut_recovers_effect_and_receipt_together",
                                     output / "crash.log", env)
    cuts = [metrics(line) for line in raw.splitlines() if line.startswith("crash_case ")]
    if [(r["cut"], r["child_exit"], r["recovered_head"], r["replay_commit"]) for r in cuts] != [
            ("before", 71, 0, 1), ("after", 72, 1, 1)]:
        raise ValueError("both physical crash boundaries must be observed")
    if any(r["reopened_effects"] != 1 or r["receipt_matches"] != "true"
           or r["partial_commits"] or r["duplicate_effects"] for r in cuts):
        raise ValueError("reopened state must contain one exact effect and its original receipt")
    binary = executable("ontobase-storage-local", ["--test", "multimodal"], output)
    release = profile == "release"
    name = "hundred_thousand_concurrent_multimodal_mutations" if release else "ten_thousand_concurrent_multimodal_mutations"
    raw, process = measured_test(binary, name, output / "mvcc.log", env, ignored=release)
    snapshots = sorted((metrics(line) for line in raw.splitlines() if line.startswith("snapshot_case ")),
                       key=lambda row: row["epoch"])
    total, = [metrics(line) for line in raw.splitlines() if line.startswith("mutations=") and "ghosts=" in line]
    if (total["mutations"] != (100_000 if release else 10_000) or total["mismatches"] or total["ghosts"]
            or len({r["epoch"] for r in snapshots}) != total["writer_snapshots"]
            or sum(r["node_states"] for r in snapshots) != total["exhaustive_node_states"]):
        raise ValueError("MVCC snapshot coverage mismatch")
    json_lines(output / "snapshots.jsonl", snapshots)
    return {"crash_cuts": cuts, "crash_process": wal_process, "mvcc": total, "process": process,
            "cases": "snapshots.jsonl", "fault_model": "Process termination within storage at the atomic"
            " WAL commit boundary (before/after SyncAll), reopen then replay the original key"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suite", choices=("all", "v0.1", "reasoner", "ann", "recovery", "qa",
                                          "multimodal", "memory", "archive"), default="all")
    parser.add_argument("--vector-inputs", type=Path, default=ROOT / "target/s10",
                        help="Frozen Sprint 10 dataset and independent MaxSim truth (see benches/sprint10/README.md)")
    parser.add_argument("--profile", choices=("ci", "release"), default="ci",
                        help="Scale workload size; both profiles use optimized Rust binaries")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--qa-model", help="Path to optional local QA model")
    parser.add_argument("--qa-chat-template", action="store_true",
                        help="Also run the preregistered Qwen GGUF chat-template comparison")
    args = parser.parse_args()
    if not 0 <= args.seed < 2**64:
        parser.error("--seed must be an unsigned 64-bit integer")
    out = args.output.resolve()
    if args.qa_chat_template and (not args.qa_model or args.suite not in ("qa", "all", "v0.1")):
        parser.error("--qa-chat-template requires a QA suite and --qa-model")
    if args.suite in ("all", "multimodal") and out.is_relative_to(args.vector_inputs.resolve()):
        parser.error("--output must be outside the frozen Sprint 10 input directory")
    out.mkdir(parents=True, exist_ok=True)
    report = {"profile": args.profile, "seed": args.seed, "suites": {}, "status": "running"}
    save(out / "summary.json", report)
    host = environment(args.profile, args.seed)
    save(out / "environment.json", host)
    env = {**os.environ, "ONTOBASE_BENCH_SEED": str(args.seed)}
    suites = {"reasoner": reasoner, "ann": ann, "recovery": recovery, "qa": None}
    if args.suite != "v0.1":
        suites.update(multimodal=lambda p, o, e: phase1.multimodal(p, o, e, args.vector_inputs.resolve()),
                      memory=phase1.memory, archive=phase1.archive)
    try:
        for name, run in suites.items():
            if args.suite not in (name, "all", "v0.1"):
                continue
            print(f"[{args.profile}] {name}", flush=True)
            dest = out / name
            dest.mkdir(exist_ok=True)
            if name == "qa" and args.qa_chat_template:
                groups = {}
                for mode in ("raw", "chat-template"):
                    phase1.command([sys.executable, ROOT / "benches/qa_compare.py", "--mode", mode,
                                    "--profile", args.profile, "--seed", str(args.seed),
                                    "--model", Path(args.qa_model).resolve(), "--output", dest / mode],
                                   dest / f"{mode}.log", env)
                    groups[mode] = json.loads((dest / mode / "summary.json").read_text(encoding="utf-8"))
                summary = {"primary": "raw", "groups": groups}
                save(dest / "summary.json", summary)
            elif name == "qa":
                argv = [sys.executable, str(ROOT / "benches" / "grounded_qa.py"), "--profile", args.profile,
                        "--seed", str(args.seed), "--output", str(dest)]
                if args.qa_model:
                    argv += ["--qa-model", str(Path(args.qa_model).resolve())]
                subprocess.run(argv, cwd=ROOT, env=env, check=True)
                summary = json.loads((dest / "summary.json").read_text(encoding="utf-8"))
            else:
                summary = run(args.profile, dest, env)
                if name != "multimodal":
                    save(dest / "summary.json", summary)
            report["suites"][name] = summary
            save(out / "summary.json", report)
        if source_digest() != host["source_sha256"]:
            raise RuntimeError("benchmark sources changed during measurement; rerun on a frozen tree")
    except BaseException:
        report["status"] = "failed"
        save(out / "summary.json", report)
        raise
    report["status"] = "passed"
    save(out / "summary.json", report)


if __name__ == "__main__":
    main()
