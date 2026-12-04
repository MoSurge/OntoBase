"""Measure a built OSEG against independent exhaustive truth and enforce Sprint 10 gates."""

import argparse
import ast
import csv
import gzip
import hashlib
import math
import os
import platform
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from measure import environment, executable, measured_test, save

SLOTS = (
    ("synthetic", "multi"),
    ("real", "multi"),
    ("real", "768"),
    ("real", "256"),
    ("real", "512"),
)
RATES = (5, 10, 50, 250, 1000)


def quantile(values, prob):
    return sorted(values)[math.ceil(len(values) * prob) - 1]


def power_policy():
    if os.name == "nt":
        result = subprocess.run(["powercfg", "/getactivescheme"], capture_output=True)
        return result.stdout.decode("oem", errors="replace").strip() or "unavailable"
    if platform.system() == "Linux":
        governor = Path("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor")
        if governor.exists():
            return governor.read_text().strip()
    return "unavailable"


def render(output, summary, failures, mode):
    lines = [
        f"# Sprint 10 · {mode}",
        "",
        "| Corpus and slot | Visible | Recall@10 | Top-128 coverage | ANN P95, ms | Exact P95, ms | Speedup |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for label, data in summary.items():
        for rate, values in data["rates_per_mille"].items():
            lines.append(
                f"| {label} · {rate / 10:g}% | {values['visible']:,} | {values['recall']:.5f} | "
                f"{values['coarse_top128_coverage']:.5f} | {values['ann_p95_ms']:.3f} | "
                f"{values['exact_p95_ms']:.3f} | {values['p95_speedup']:.3f}× |"
            )
    lines += [
        "",
        "| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | "
        "Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |",
        "| --- | ---: | ---: | ---: | ---: | ---: |",
    ]
    for label, data in summary.items():
        lines.append(
            f"| {label} | {data['coarse_bytes']:,} | {data['raw_bytes']:,} | "
            f"{data['navigation_bytes']:,} | {data['oseg_bytes']:,} | "
            f"{data['process']['peak_rss_bytes']:,} |"
        )
    if failures:
        lines += ["", "### Thresholds missed", ""] + ["- " + f for f in failures]
    lines += [
        "",
        "[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)",
        "",
        "Each compressed TSV contains query-level rankings, coverage, work and both latency samples. "
        "Peak RSS covers the complete benchmark process, including index construction.",
    ]
    (output / "README.md").write_text("\n".join(lines) + "\n", encoding="utf-8")


def report(path, calibration, ci=False):
    with path.open(encoding="utf-8", newline="") as src:
        rows = list(csv.DictReader(src, delimiter="\t"))
    held_out = range(32, 48 if ci else 160)
    queries = range(32) if calibration else held_out
    rounds = range(1 if calibration or ci else 5)
    expected = {(q, r, s) for s in RATES for r in rounds for q in queries}
    actual = {(int(x["q"]), int(x["round"]), int(x["rate_pm"])) for x in rows}
    if len(rows) != len(expected) or actual != expected:
        raise ValueError(f"incomplete/duplicate query matrix in {path}")
    result = {}
    for sigma in RATES:
        samples = [x for x in rows if int(x["rate_pm"]) == sigma]

        def values(key):
            return [int(x[key]) for x in samples]

        ann_p95, exhaustive_p95 = (
            quantile(values("ann_us"), 0.95),
            quantile(values("exact_us"), 0.95),
        )
        result[sigma] = {
            "visible": int(samples[0]["visible"]),
            "recall": statistics.mean(values("matches")) / 10,
            "minimum_recall": min(values("matches")) / 10,
            "zero_overlap_results": sum(v == 0 for v in values("matches")),
            "short_results": sum(v < 10 for v in values("hits"))
            if "hits" in samples[0]
            else None,
            "coarse_top10_recall": statistics.mean(values("coarse10")) / 10,
            "coarse_top128_coverage": statistics.mean(values("coarse128")) / 10,
            "ann_p50_ms": quantile(values("ann_us"), 0.5) / 1000,
            "ann_p95_ms": ann_p95 / 1000,
            "exact_p95_ms": exhaustive_p95 / 1000,
            "exact_p50_ms": quantile(values("exact_us"), 0.5) / 1000,
            "p95_speedup": exhaustive_p95 / max(1, ann_p95),
            "mean_reranked": statistics.mean(values("reranked")),
            "mean_scored": statistics.mean(values("scored")),
            "mean_links": statistics.mean(values("links")),
            "mean_token_dots": statistics.mean(values("ann_token_dots")),
            "mean_raw_bytes": statistics.mean(values("ann_raw_bytes")),
            "mean_exhaustive_token_dots": statistics.mean(values("brute_token_dots")),
            "routes": sorted({row["route"] for row in samples}),
            "reference_order_mismatches": sum(not v for v in values("exact_order_ok")),
            "max_score_error_ratio": max(
                float(x["max_score_error_ratio"]) for x in samples
            ),
        }
    return result


def read_measurements(raw, process, path, model, mode, output, label, calibration, ci):
    match = re.search(
        r"build_s=(\S+) coarse_bytes=(\d+) raw_bytes=(\d+) oseg_bytes=(\d+)", raw
    )
    if not match:
        raise ValueError(f"missing OSEG measurements in {label}")
    build, coarse, original, oseg = match.groups()
    section_match = re.search(r"sections=(\[.*?\])", raw)
    sections = dict(ast.literal_eval(section_match.group(1))) if section_match else {}
    if set(sections) != set(range(0x110, 0x117)):
        raise ValueError(f"missing rev3 block census in {label}")
    table = path / f"{model}-{mode}.tsv"
    with (
        table.open("rb") as source,
        (output / (label + ".tsv.gz")).open("wb") as target,
    ):
        with gzip.GzipFile(fileobj=target, mode="wb", mtime=0) as zipped:
            shutil.copyfileobj(source, zipped)
    with table.open("rb") as source:
        checksum = hashlib.file_digest(source, "sha256").hexdigest()
    metrics = report(table, calibration, ci)
    return {
        "build_seconds": float(build),
        "coarse_bytes": int(coarse),
        "raw_bytes": int(original),
        "oseg_bytes": int(oseg),
        "process": process,
        "mapped_index_bytes_excluding_original_payload": int(oseg) - int(original),
        "navigation_bytes": sections[0x113],
        "section_payload_bytes": {hex(kind): size for kind, size in sections.items()},
        "query_tsv_sha256": checksum,
        "rates_per_mille": metrics,
    }


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--base", required=True, type=Path)
    p.add_argument("--output", required=True, type=Path)
    p.add_argument("--calibrate", action="store_true")
    p.add_argument("--only", choices=[a + "-" + b for a, b in SLOTS])
    p.add_argument("--profile", choices=["ci", "release"], default="release")
    args = p.parse_args()
    ci = args.profile == "ci"
    if ci and args.only:
        p.error("CI always selects the 2,000-document offline corpus")
    output = args.output
    output.mkdir(parents=True, exist_ok=True)
    host = environment(
        "sprint10-calibration" if args.calibrate else f"sprint10-{args.profile}", 42
    )
    host.update(
        power_policy=power_policy(), temperature="not sampled", search_threads=1
    )
    save(output / "environment.json", host)
    binary = executable("ontobase-segment", ["--test", "sprint10_retrieval"], output)
    summary = {}
    failures = []
    for dataset, model in (("synthetic-ci", "multi"),) if ci else SLOTS:
        label = f"{dataset}-{model}"
        if args.only and label != args.only:
            continue
        path = (args.base / dataset).resolve()
        mode = "calibration" if args.calibrate else "release"
        env = dict(os.environ, ONTOBASE_S10_DATA=str(path), ONTOBASE_S10_MODEL=model)
        env.pop("ONTOBASE_S10_DIAGNOSE", None)
        if ci:
            env["ONTOBASE_S10_CI"] = "1"
        else:
            env.pop("ONTOBASE_S10_CI", None)
        if args.calibrate:
            env["ONTOBASE_S10_CALIBRATE"] = "1"
        else:
            env.pop("ONTOBASE_S10_CALIBRATE", None)
        raw, process = measured_test(
            binary,
            "multimodal_filtered_retrieval",
            output / (label + ".log"),
            env,
            ignored=True,
        )
        data = read_measurements(
            raw, process, path, model, mode, output, label, args.calibrate, ci
        )
        summary[label] = data
        metrics = data["rates_per_mille"]
        for rate, row in metrics.items():
            print(
                f"{label} sigma={rate / 10:g}% Recall@10={row['recall']:.5f} "
                f"P95={row['ann_p95_ms']:.3f}ms speedup={row['p95_speedup']:.3f}x",
                flush=True,
            )
            minimum = {"multi": 0.95, "256": 0.95, "512": 0.98}.get(model)
            if row["reference_order_mismatches"]:
                failures.append(
                    f"{label} at {rate / 10:g}%: optimized exhaustive ranks disagree with the independent f64 oracle in {row['reference_order_mismatches']} samples"
                )
            if row["max_score_error_ratio"] > 1e-5:
                failures.append(
                    f"{label} at {rate / 10:g}%: exact score error ratio {row['max_score_error_ratio']:.6g} > 1e-5"
                )
            if minimum is not None and row["recall"] < minimum:
                failures.append(
                    f"{label} at {rate / 10:g}%: Recall@10 {row['recall']:.5f} < {minimum}"
                )
            if model == "multi" and not ci and rate >= 50 and row["p95_speedup"] < 2.0:
                failures.append(
                    f"{label} at {rate / 10:g}%: P95 speedup {row['p95_speedup']:.3f}x < 2.0x"
                )
        save(output / "summary.json", summary)
    if "real-768" in summary:
        full = summary["real-768"]
        for m, ratio, delta in [("256", 0.40, 0.03), ("512", 0.72, 0.01)]:
            if f"real-{m}" not in summary:
                continue
            reduced = summary[f"real-{m}"]
            if reduced["coarse_bytes"] > ratio * full["coarse_bytes"]:
                failures.append(f"MRL-{m}: coarse bytes above {ratio}")
            for rate in RATES:
                gain = (
                    full["rates_per_mille"][rate]["recall"]
                    - reduced["rates_per_mille"][rate]["recall"]
                )
                if gain > delta + 1e-12:
                    failures.append(f"MRL-{m}/{rate}: recall drop {gain}")
    save(
        output / "gates.json",
        {
            "profile": args.profile,
            "mode": mode,
            "scope": args.only or "all",
            "violations": failures,
        },
    )
    render(output, summary, failures, f"{args.profile} {mode}" if ci else mode)
    if failures:
        print("\n".join(failures))
        if not args.calibrate:
            raise SystemExit(1)


if __name__ == "__main__":
    main()
