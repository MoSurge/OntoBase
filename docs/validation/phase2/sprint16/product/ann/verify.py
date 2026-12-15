"""Verify the archived ordered Top-10 observations without the private model cache."""
import ast
import collections
import json
import math
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(HERE))
from regress import check
from verify_speed import check as check_speed


def main():
    if not __debug__:
        raise RuntimeError("enable assertions")
    summary = json.loads((HERE / "summary.json").read_bytes())
    assert len(set(summary["blind_query_ids"])) == 128 and summary["seed"] == 42
    assert summary["warmup_per_arm"] == 20
    calibration_truth = {}
    chosen = next(c for c in (32, 64, 128)
                  if all(summary["calibration"][f"{arm}-{c}"]["matched"] == 320 for arm in ("C1", "B3")))
    assert chosen == summary["cap"] == 32
    for name, offset, n, caps in (("calibrate", 0, 32, [32, 64, 128]),
                                  ("regression", 32, 128, [0, chosen, 10000]),
                                  ("blind", 160, 128, [0, chosen, 10000])):
        groups = collections.defaultdict(dict)
        gold = {}
        lines = (HERE / (name + ".txt")).read_text(encoding="utf8").splitlines()
        assert lines[-1] == "exit=0"
        for line in lines:
            if not line.startswith("sample "):
                continue
            fields = line.split(maxsplit=10)
            arm = fields[1]
            q, cap, ns, hits, scored, raw, centers, links = map(int, fields[2:10])
            ref, selected = ast.literal_eval(fields[-1].replace("] [", "], ["))
            assert all(len(t) == len(set(t)) == 10 and 0 <= min(t) <= max(t) < 10000
                       for t in [ref, selected])
            assert len(set(ref) & set(selected)) == hits
            assert gold.setdefault((arm, q), ref) == ref
            if name == "calibrate":
                calibration_truth[arm, q] = ref
            if cap:
                assert (scored, raw, centers, links) == (10000, cap, 0, 0)
            if cap == 10000:
                assert ref == selected
            key = f"{arm}-{cap}"
            assert q not in groups[key]
            groups[key][q] = (ns, hits, scored, raw, centers, links)
        assert set(groups) == {f"{arm}-{c}" for arm in ("C1", "B3") for c in caps}
        for key, samples in groups.items():
            assert sorted(samples) == list(range(offset, offset + n))
            totals = summary["calibration" if name == "calibrate" else name][key]
            assert (totals["samples"], totals["denominator"]) == (n, n*10)
            for ix, field in enumerate(("matched", "scored", "reranked", "routing", "links"), 1):
                assert totals[field] == sum(row[ix] for row in samples.values())
            times = sorted(row[0] for row in samples.values())
            assert totals["p50_p95_ms"] == [times[math.ceil(p*n)-1] / 1e6 for p in (.5, .95)]
            assert totals["recall"] == totals["matched"] / (n*10)
            if key.endswith(f"-{chosen}"):
                assert totals["recall"] >= .99
        print(f"{name}: {n} x 2 arms x 3 modes, ordered truth, budgets, counts and percentiles verified")
    traces = (HERE / "ablation.txt").read_text(encoding="utf-8")
    assert traces.count("test result: ok.") == 5 and traces.strip().endswith("exit=0")
    variants = collections.defaultdict(dict)
    for line in traces.splitlines():
        if not line.startswith("probe "):
            continue
        _, case, arm, i, hit, scored, links, raw, lists = line.split(maxsplit=8)
        ref, observed = ast.literal_eval(lists.replace("] [", "], ["))
        assert ref == calibration_truth[arm, int(i)] and len(set(observed)) == 10
        assert int(hit) == len(set(observed) & set(ref))
        assert int(scored) <= (4096 if case == "score" else 8192)
        assert int(links) <= (16384 if case == "link" else 65536)
        assert int(raw) == 128 and int(i) not in variants[case, arm]
        variants[case, arm][int(i)] = int(hit)
    assert set(variants) == {(c, arm) for c in ("default", "entry", "beam", "link", "score")
                             for arm in ("C1", "B3")}
    assert all(len(rows) == 32 for rows in variants.values())
    print("Calibration-only ablations:", {k: sum(v.values()) for k,v in variants.items()})
    memory = json.loads((HERE / "memory.json").read_bytes())
    assert set(memory) == set(summary["regression"])
    for sample in memory.values():
        assert sample["checked"] == 256 and sample["exit"] == 0
        assert sample["peak_bytes"] >= sample["current_bytes"] > 0
    controls = check(HERE, archived=True)
    assert controls == json.loads((HERE / "functional.json").read_bytes())
    byte_counts = {}
    for name in ("real-768", "real-256", "real-512"):
        slot = controls[name]
        byte_counts[name] = int(re.search(r"coarse_bytes=(\d+)", " ".join(slot["metadata"]))[1])
        minimum = .95 if name == "real-256" else .98
        assert min(row["recall"] for row in slot["per_mille"].values()) >= minimum
    assert byte_counts["real-256"] <= byte_counts["real-768"] * .40
    assert byte_counts["real-512"] <= byte_counts["real-768"] * .72
    print("MUVERA/MRL: 3,200 distinct observations vs 16,000 control rows verified")
    million = (HERE / "million.txt").read_text(encoding="utf-8")
    assert million.strip().endswith("exit=0")
    observed = {}
    for line in million.splitlines():
        if line.startswith("sigma="):
            rate = float(line.split("%")[0].split("=")[1])
            assert "recall@10=1.00000 (160/160)" in line and rate not in observed
            observed[rate] = float(re.search(r"scored/visible=(\S+)", line)[1])
    assert set(observed) == {.5, 1, 5, 25}
    assert max(observed[5], observed[25]) < .15
    ghosts = (HERE / "ghost.txt").read_text(encoding="utf-8")
    assert ghosts.strip().endswith("exit=0")
    assert re.search(r"mutations=100000 inserts=\d+ deletes=\d+ .* mismatches=0 ghosts=0 ", ghosts)
    assert "hundred_thousand_concurrent_multimodal_mutations ... ok" in ghosts
    unit = (HERE / "unit.txt").read_text(encoding="utf-8")
    assert unit.strip().endswith("exit=0")
    assert "dense_modes_apply_one_budget_and_global_ties_after_visibility_and_l0_suppression ... ok" in unit
    assert "explicit_dense_search_obeys_mask_ties_and_both_hard_budgets ... ok" in unit
    print("1M filtered ANN / 100k cross-modal MVCC / opt-in budget checks verified")
    check_speed(HERE / "speed")


if __name__ == "__main__":
    main()
