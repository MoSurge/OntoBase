"""Read-only replay of archived Stage 1 observations and two quantization counterfactuals.

Writes only to stdout. Python and NumPy belong to the experiment environment.
No Rust endpoint, network requests, parameter fitting or new timing measurements.
"""
import argparse
import csv
import gzip
import hashlib
import json
import platform
from collections import Counter
from pathlib import Path

import numpy as np


def row_sum(a):
    # Match the left-to-right f64 reductions (avoid pairwise summation).
    return np.add.accumulate(a, axis=1)[:, -1].copy()


def unit(file, count):
    x = np.fromfile(file, "<f4").astype("f8").reshape(count, 768)
    n = np.sqrt(row_sum(x * x))
    assert (n > 0).all()
    return (x / n[:, None]).astype("f4").astype("f8")


def rotate(x, predicate):
    seed = 0xBDF0B9EE2B13014D ^ ((predicate << 32) | 1)
    mask = (1 << 64) - 1

    def sign(i):
        z = (seed + i) & mask
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & mask
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & mask
        return (-1 if (z ^ (z >> 31)) & 1 else 1) / 32

    b = np.zeros((len(x), 1024))
    b[:, :768] = x * [sign(i) for i in range(768)]
    for h in [1 << k for k in range(10)]:
        y = b.reshape(-1, 2 * h)
        lo, hi = y[:, :h].copy(), y[:, h:].copy()
        y[:, :h], y[:, h:] = lo + hi, lo - hi
    return b


def rounded(x):
    # Rust f64::round uses ties away from zero.
    return np.trunc(x) + (np.abs(x - np.trunc(x)) >= .5) * np.sign(x)


def coarse(doc, query, predicate, bits):
    # These two panels only, not a general vector codec. See vector/quant.rs.
    z = rotate(doc, predicate)
    n = row_sum(z * z)
    limit = (1 << bits) - 1
    step = {4: .335, 5: .188}[bits] * np.sqrt(n / 1024)
    for _ in range(3):
        y = 2 * np.clip(rounded(z / step[:, None] + limit / 2), 0, limit) - limit
        xy = row_sum(z * y)
        step = 2 * xy / row_sum(y * y)
    q = rotate(query, predicate)
    scale = np.max(abs(q), axis=1) / 32767
    w = rounded(q / scale[:, None])
    # Centered integer dot products stay below 1024 * 32767 * 31 < 2**53.
    score = (n / xy)[None, :] * scale[:, None] * (w @ y.T)
    if predicate == 43:
        return row_sum(q * q)[:, None] + n[None, :] - 2 * score
    return -score


def observations(rows, truth):
    missed = {(i, d) for i in truth for d in truth[i] if d not in rows[i]}
    return {
        "queries": len(rows),
        "incomplete": len({i for i, _ in missed}),
        "matched": len(truth) * 10 - len(missed),
        "denominator": len(truth) * 10,
        "missed_exact_rank_1_based": dict(sorted(
            Counter(truth[i].index(d) + 1 for i, d in missed).items())),
    }, missed


def summary(cost, truth, missed):
    # Ties are pessimistically assigned the last rank of the tie group.
    ranks = {(q, d): int((cost[q] <= cost[q][d]).sum()) for q in truth for d in truth[q]}
    return {
        "pairs": sum(len(row) for row in cost.values()),
        "max_gold_rank": max(ranks.values()),
        "exhaustive_code_scan_losses_by_cap": {
            k: sum(v > k for v in ranks.values()) for k in (10, 32, 60, 128)
        },
        "misses_qid_doc_exactRank_codeRank": [
            [q, d, truth[q].index(d) + 1, ranks[q, d]] for q, d in sorted(missed)
        ],
    }


def shortlist_checks(path, masks, cost, measured):
    counts = Counter()
    exact = Counter()
    exhaustive = {}
    records = set()
    with gzip.open(path, "rt", encoding="utf-8") as f:
        for r in csv.DictReader(f, delimiter="\t"):
            size, q = int(r["visible"]), int(r["q"])
            records.add((size, q, int(r["round"])))
            ids = list(map(int, r["coarse_ids"].split(",")))
            if (size, q) not in exhaustive:
                eligible = masks[q, :size]
                exhaustive[size, q] = sorted(
                    eligible, key=lambda j: (cost[q][j], j)
                )[:min(128, size)]
            assert sorted(ids, key=lambda j: (cost[q][j], j)) == ids
            assert len(set(ids)) == min(128, size)
            if ids == exhaustive[size, q]:
                exact[size] += 1
            counts[size] += 1
            if size == 10000:
                assert int(r["scored"]) == measured[q]["scored"]
                assert list(map(int, r["ordered_hits"].split(","))) == measured[q]["ids"]
                assert set(measured[q]["truth"]) - set(ids) == (
                    set(measured[q]["truth"]) - set(measured[q]["ids"]))
    assert len(records) == sum(counts.values()) == 3200
    return {size: [exact[size], count] for size, count in sorted(counts.items())}


def read_json(path):
    return json.loads(path.read_bytes())


def read_rows(path):
    return [json.loads(x) for x in path.read_bytes().splitlines()]


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def replay(root):
    real = root / "OntoBase-paper-assets/sprint10/real"
    experiments = root / "OntoBase-paper-experiments"
    results = experiments / "baremetal-stage1/results"
    c1 = results / "suite-c/c1/main/ontobase"
    b3 = results / "suite-b/b3/real-768"
    datasets = [real / f for f in ("mrl-doc.f32", "mrl-query.f32", "mrl-truth.f64", "masks.u32")]
    docs = unit(datasets[0], 10000)
    queries = unit(datasets[1], 160)
    oracle = np.fromfile(datasets[2], "<f8").reshape(160, 10000)
    masks = np.fromfile(datasets[3], "<u4").reshape(160, 10000)
    tsv = results / "suite-r/multimodal/real-768.tsv.gz"
    sources = datasets + [tsv] + [c1 / f for f in ("segments.json", "settings.json", "query.jsonl")]
    sample = range(32, 160)
    c = {x["q"]: x for x in read_rows(c1 / "query.jsonl")
         if x["kind"] == "query" and x["visible"] == 10000}
    assert sorted(c) == list(sample)
    assert all(x["hits"] == x["accepted"] for x in c.values())
    graph = read_json(c1 / "segments.json")
    assert len(graph) == 1 and graph[0]["vector_rows"] == 10000
    truth = {q: np.argsort(-oracle[q], kind="stable")[:10].tolist() for q in sample}
    gaps = []
    for q in sample:
        # Four f64 lanes, f32 input, same lane ordering as kernels::l2.
        lanes = np.zeros((10000, 4))
        for j in range(0, 768, 4):
            diff = docs[:, j:j + 4] - queries[q, j:j + 4]
            lanes += diff * diff
        dist = row_sum(lanes)
        order = np.argsort(dist, kind="stable")[:11].tolist()
        assert order[:10] == truth[q]
        assert sorted(c[q]["hits"], key=lambda i: (dist[i], i)) == c[q]["hits"]
        gaps.append(float(dist[order[10]] - dist[order[9]]))
    assert min(gaps) > 0
    c_stats, c_lost = observations({q: c[q]["hits"] for q in sample}, truth)
    c_stats.update(
        graph_kept_all_queries=len(c), min_L2_gap_10_11=min(gaps), L2_order_truth_agrees=len(gaps),
        vector_share=sum(x["vector_ns"] for x in c.values()) / sum(x["ns"] for x in c.values()),
        latency_ns={k: [sorted(x[k] for x in c.values())[idx] for idx in (63, 121)]
                    for k in ("vector_ns", "graph_ns", "ns")},
    )
    # Keep original query IDs while computing only the 128 measured rows.
    def costs(p, bits):
        result = dict(zip(sample, coarse(docs, queries[32:], p, bits), strict=True))
        return result

    c_cost = costs(43, 5)
    b_cost = costs(24, 4)
    arms, seen, missing = {}, {}, {}
    for arm in ("pre", "post10", "post100", "post1000"):
        path = b3 / f"1000-{arm}.stdout.txt"
        sources.append(path)
        rows = {x["query"]: x for x in read_rows(path)}
        assert sorted(rows) == list(sample)
        assert all(rows[q]["truth"] == truth[q] for q in sample)
        seen[arm] = rows
        info, missing[arm] = observations({q: rows[q]["ids"] for q in sample}, truth)
        info.update(
            top10_identical_to_pre=sum(rows[q]["ids"] == seen["pre"][q]["ids"] for q in sample),
            ranges={k: [f(r[k] for r in rows.values()) for f in (min, max)]
                    for k in ("scored", "routing_scores", "links", "reranked")},
            hit_max_scores=sum(x["scored"] == 8192 for x in rows.values()),
            hit_max_links=sum(x["links"] == 65536 for x in rows.values()),
            p95_ns=sorted(x["ns"] for x in rows.values())[121],
        )
        arms[arm] = info
    controls, puffin = {}, {}
    for platform_name, folder in [("stage1", results / "suite-b"), ("local", experiments / "exp-b/results")]:
        b3_file = folder / "b3_filtered_ann.json"
        b4_file = folder / "b4_stream_and_puffin.json"
        sources.extend([b3_file, b4_file])
        controls[platform_name] = {
            f"{r['panel']}_{r['arm']}": [r["matches"], r["denominator"], r["p95_us"]]
            for r in read_json(b3_file)["cells"] if r["rate_pm"] == 1000
        }
        cold = read_json(b4_file)["puffin"]
        assert cold["warmup_per_cell"] == 20 and cold["samples_per_cell"] == 120
        puffin[platform_name] = {}
        for panel, values in cold["panels"].items():
            for case in ("hit", "miss"):
                metrics = values[case]
                assert all(metrics[m]["false_negatives"] == 0 for m in ("off", "public", "pinned"))
                puffin[platform_name][f"{panel}_{case}"] = {
                    mode: [metrics[mode][k] for k in ("n", "p95_us", "false_positives")]
                    + [metrics[mode]["per_query"]["all_bytes"]]
                    for mode in ("public", "pinned", "off")
                }
    return {
        "replay_environment": [platform.system(), platform.machine(), platform.python_version(), np.__version__],
        "inputs_sha256": {p.relative_to(root).as_posix(): digest(p) for p in sources},
        "archived_C1": c_stats,
        "archived_B3": arms,
        "miss_sets": {
            "shared_C1_B3_pre": len(c_lost & missing["pre"]),
            "B3_pre_recovered_post1000": len(missing["pre"] - missing["post1000"]),
            "B3_pre_new_misses_post1000": len(missing["post1000"] - missing["pre"]),
        },
        "code_scan_model_C1": summary(c_cost, truth, c_lost),
        "code_scan_model_B3": summary(b_cost, truth, missing["pre"]),
        "shortlists_equal_to_exhaustive_ordered_topC_and_checked_by_visible_rows": shortlist_checks(
            tsv, masks, b_cost, seen["pre"]),
        "archived_B3_matches_denominator_p95us": controls,
        "archived_B4_n_p95us_falsepositives_meanBytes": puffin,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", type=Path, required=True)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    if not __debug__:
        parser.error("assertions must be enabled")
    result = json.dumps(replay(args.archive), indent=2, allow_nan=False)
    if not args.verify:
        print(result)
        return
    captured = read_json(Path(__file__).with_name("replay.json"))
    current = json.loads(result)
    for obj in (current, captured):
        del obj["replay_environment"]
    if current != captured:
        raise SystemExit("replay mismatch")
    print("verified C1+B3 128 queries each, 3200 shortlist orders and B4 panels")


if __name__ == "__main__":
    main()
