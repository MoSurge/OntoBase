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


def input_fingerprints(base, slots):
    paths = set()
    for dataset, model in slots:
        prefix = "multi" if model == "multi" else "mrl"
        paths.add(Path(dataset) / "masks.u32")
        paths.add(Path(dataset) / f"{prefix}-truth.f64")
        paths.update(
            Path(dataset) / f"{prefix}-{family}.{ext}"
            for family in ("doc", "query")
            for ext in ("idx", "f32")
        )
    result = {}
    for path in sorted(paths):
        with (base / path).open("rb") as source:
            result[path.as_posix()] = hashlib.file_digest(source, "sha256").hexdigest()
    return result


def render(output, summary, failures, mode):
    lines = [
        f"# Sprint 10 · {mode}",
        "",
        "| Corpus and slot | Visible | Raw doc cap | Recall@10 | Top-C coverage | ANN P95, ms | Exact P95, ms | Speedup |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for label, data in summary.items():
        for rate, values in data["rates_per_mille"].items():
            lines.append(
                f"| {label} · {rate / 10:g}% | {values['visible']:,} | {values['candidate_limit']:,} | {values['recall']:.5f} | "
                f"{values['coarse_topc_coverage']:.5f} | {values['ann_p95_ms']:.3f} | "
                f"{values['exact_p95_ms']:.3f} | {values['p95_speedup']:.3f}× |"
            )
    lines += [
        "",
        "| Corpus and slot | Mean documents reranked | Scored (mean / max) | Mean links | Mean raw bytes read (ANN / exhaustive) |",
        "| --- | ---: | ---: | ---: | ---: |",
    ]
    for label, data in summary.items():
        for rate, values in data["rates_per_mille"].items():
            lines.append(
                f"| {label} · {rate / 10:g}% | {values['mean_reranked']:,.1f} | "
                f"{values['mean_scored']:,.1f} / {values['max_scored']:,} | {values['mean_links']:,.1f} | "
                f"{values['mean_raw_bytes']:,.0f} / {values['mean_exhaustive_raw_bytes']:,.0f} |"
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
        "The byte counts describe original vector payloads read by the timed query paths. "
        "Independent f64 and per-candidate verification runs outside those timers. "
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
            "coarse_topc_coverage": statistics.mean(values("coarse_c")) / 10,
            "candidate_limit": max(values("candidate_limit")),
            "max_reranked": max(values("reranked")),
            "ann_p50_ms": quantile(values("ann_us"), 0.5) / 1000,
            "ann_p95_ms": ann_p95 / 1000,
            "exact_p95_ms": exhaustive_p95 / 1000,
            "exact_p50_ms": quantile(values("exact_us"), 0.5) / 1000,
            "p95_speedup": exhaustive_p95 / max(1, ann_p95),
            "mean_reranked": statistics.mean(values("reranked")),
            "mean_scored": statistics.mean(values("scored")),
            "max_scored": max(values("scored")),
            "mean_links": statistics.mean(values("links")),
            "mean_token_dots": statistics.mean(values("ann_token_dots")),
            "mean_raw_bytes": statistics.mean(values("ann_raw_bytes")),
            "max_raw_bytes": max(values("ann_raw_bytes")),
            "mean_exhaustive_raw_bytes": statistics.mean(values("brute_raw_bytes")),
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


def candidate_audit(path, output, label):
    results = output / f"{label}-candidate-ceilings.tsv"
    shutil.copyfile(path / "candidate-ceilings.tsv", results)
    with results.open(encoding="utf-8", newline="") as source:
        rows = list(csv.DictReader(source, delimiter="\t"))
    keys = {(int(row["query"]), int(row["rate_pm"])) for row in rows}
    if len(rows) != 32 * len(RATES) or keys != {
        (q, r) for q in range(32) for r in RATES
    }:
        raise ValueError(f"incomplete calibration ceiling table: {results}")
    summary = {}
    for rate in RATES:
        group = [r for r in rows if int(r["rate_pm"]) == rate]
        counts = {
            stage: sum(int(r[stage]) for r in group)
            for stage in (
                "navigation_matches",
                "quantized_matches",
                "unquantized_matches",
            )
        }
        counts.update(
            denominator=320,
            candidate_limit=int(group[0]["cap"]),
            score_budget_saturated=sum(r["scored"] == r["score_limit"] for r in group),
            link_budget_saturated=sum(r["links"] == r["link_limit"] for r in group),
            lost_to_navigation=sum(
                len(r["lost_to_navigation"].split(","))
                for r in group
                if r["lost_to_navigation"]
            ),
            gained_by_navigation=sum(
                len(r["gained_by_navigation"].split(","))
                for r in group
                if r["gained_by_navigation"]
            ),
        )
        summary[rate] = counts
    return summary


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--base", required=True, type=Path)
    p.add_argument("--output", required=True, type=Path)
    p.add_argument("--calibrate", action="store_true")
    p.add_argument(
        "--diagnose",
        action="store_true",
        help="compare the actual graph shortlist and both exhaustive FDE rankings on 32 isolated calibration queries",
    )
    p.add_argument("--only", choices=[a + "-" + b for a, b in SLOTS])
    p.add_argument("--profile", choices=["ci", "release"], default="release")
    p.add_argument(
        "--muvera",
        type=int,
        nargs=6,
        metavar=("R", "H", "P", "MIN_DOCS", "PER_MILLE", "MAX_DOCS"),
        help="override MUVERA slot geometry and bounded rerank curve",
    )
    p.add_argument(
        "--muvera-budget",
        type=int,
        nargs=3,
        metavar=("FDE_SCORES", "LINK_READS", "RAW_DOCS"),
        help="request-wide upper bounds for multi-vector search",
    )
    args = p.parse_args()
    ci = args.profile == "ci"
    if args.diagnose:
        if ci or (args.only and not args.only.endswith("-multi")):
            p.error(
                "--diagnose requires calibration on a full-size multi-vector corpus"
            )
        args.calibrate = True
    if not args.calibrate and (
        args.muvera
        or args.muvera_budget
        or any(
            os.environ.get(key)
            for key in (
                "ONTOBASE_S10_MUVERA",
                "ONTOBASE_S10_BUDGET",
                "ONTOBASE_S10_DUMP_OSEG",
            )
        )
    ):
        p.error(
            "release/CI runs use the product slot and request budget; overrides are permitted only on the isolated calibration panel"
        )
    if args.muvera_budget and not (
        0 < args.muvera_budget[0] <= 8_192
        and 0 < args.muvera_budget[1] <= 65_536
        and args.muvera_budget[2] > 0
    ):
        p.error(
            "MUVERA requires at most 8,192 scores and 65,536 link reads, with a positive raw-doc cap"
        )
    if ci and args.only:
        p.error("CI always selects the 2,000-document offline corpus")
    if args.calibrate and not (args.base / "calibration.json").is_file():
        p.error(
            "run calibration_inputs.py first and pass its isolated output as --base"
        )
    if not args.calibrate and (args.base / "calibration.json").exists():
        p.error("a release run requires the full corpus")
    if os.environ.get("ONTOBASE_S10_DUMP_OSEG") and not args.only:
        p.error("select one slot with --only when exporting its calibration segment")
    output = args.output.resolve()
    if output.is_relative_to(args.base.resolve()):
        p.error("--output must be outside the frozen input directory")
    if dump := os.environ.get("ONTOBASE_S10_DUMP_OSEG"):
        if not Path(dump).resolve().is_relative_to(output):
            p.error("the optional diagnostic segment must be inside --output")
    output.mkdir(parents=True, exist_ok=True)
    host = environment(
        "sprint10-calibration" if args.calibrate else f"sprint10-{args.profile}", 42
    )
    host.update(
        power_policy=power_policy(),
        temperature="not sampled",
        search_threads=1,
        muvera_override=args.muvera,
        muvera_budget_override=args.muvera_budget,
    )
    slots = [
        (dataset, model)
        for dataset, model in ((("synthetic-ci", "multi"),) if ci else SLOTS)
        if (not args.only or f"{dataset}-{model}" == args.only)
        and (not args.diagnose or model == "multi")
    ]
    if args.calibrate:
        with (args.base / "calibration.json").open("rb") as manifest:
            host["input_manifest_sha256"] = hashlib.file_digest(
                manifest, "sha256"
            ).hexdigest()
    else:
        host["input_sha256"] = input_fingerprints(args.base, slots)
    save(output / "environment.json", host)
    binary = executable("ontobase-segment", ["--test", "sprint10_retrieval"], output)
    summary = {}
    failures = []
    for dataset, model in slots:
        label = f"{dataset}-{model}"
        path = (args.base / dataset).resolve()
        mode = "calibration" if args.calibrate else "release"
        env = dict(os.environ, ONTOBASE_S10_DATA=str(path), ONTOBASE_S10_MODEL=model)
        env.pop("ONTOBASE_S10_DIAGNOSE", None)
        if args.diagnose:
            env["ONTOBASE_S10_DIAGNOSE"] = "1"
        for key, setting in [
            ("ONTOBASE_S10_MUVERA", args.muvera),
            ("ONTOBASE_S10_BUDGET", args.muvera_budget),
        ]:
            if model == "multi" and setting is not None:
                env[key] = ",".join(map(str, setting))
            else:
                env.pop(key, None)
        if ci:
            env["ONTOBASE_S10_CI"] = "1"
        else:
            env.pop("ONTOBASE_S10_CI", None)
        if args.calibrate:
            env["ONTOBASE_S10_CALIBRATE"] = "1"
        else:
            env.pop("ONTOBASE_S10_CALIBRATE", None)
        # A failing slot leaves its complete or partial measurements here for inspection.
        scratch = output / "measurements" / label
        if not scratch.resolve().is_relative_to(output):
            p.error("the slot measurement directory resolves outside --output")
        scratch.mkdir(parents=True, exist_ok=False)
        env["ONTOBASE_S10_OUTPUT"] = str(scratch)
        if dump:
            env["ONTOBASE_S10_DUMP_OSEG"] = str(scratch / "diagnostic.oseg")
        raw, process = measured_test(
            binary, "multimodal_filtered_retrieval", output / (label + ".log"), env,
            ignored=True,
        )
        if dump:
            for file in (scratch / "diagnostic.oseg", scratch / "diagnostic.scores.f64"):
                if file.is_file():
                    dest = Path(dump).resolve()
                    if file.name.endswith(".scores.f64"):
                        dest = dest.with_suffix(".scores.f64")
                    if dest != file:
                        with dest.open("xb") as target, file.open("rb") as source:
                            shutil.copyfileobj(source, target)
                        file.unlink()
        if args.diagnose:
            summary[label] = candidate_audit(scratch, output, label)
            save(output / "candidate-ceilings.json", summary)
            (scratch / "candidate-ceilings.tsv").unlink()
            continue
        data = read_measurements(
            raw, process, scratch, model, mode, output, label, args.calibrate, ci
        )
        # read_measurements retained this exact TSV in <label>.tsv.gz plus its raw digest.
        (scratch / f"{model}-{mode}.tsv").unlink()
        settings = re.search(r"persisted_muvera=([0-9,]+)", raw)
        budget = re.search(
            r"request_budget=([0-9,]+) slot_digest=\[([0-9a-f, ]+)\]", raw
        )
        if not budget or (model == "multi" and not settings):
            raise ValueError(f"missing persisted slot parameters or budget for {label}")
        measured = {
            "muvera": list(map(int, settings[1].split(","))) if settings else None,
            "budget": list(map(int, budget[1].split(","))),
            "persisted_slot_digest": "".join(budget[2].split(", ")),
        }
        if (
            model == "multi"
            and not args.calibrate
            and (
                measured["muvera"] != [16, 4, 32, 172, 170, 1536]
                or measured["budget"] != [8192, 65536, 1536]
            )
        ):
            failures.append(
                f"{label}: product defaults differ from the frozen MUVERA contract"
            )
        host.setdefault("measured_slots", {})[label] = measured
        save(output / "environment.json", host)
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
    if args.diagnose:
        return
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
