"""Offline audit of Sprint 16 evidence, run with python -B (3.11+)."""
import argparse
import collections
import hashlib
import json
import re
import subprocess
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[4]
BASE = "31bfbb0e6e9035d3da566ae244eba11c153e79ea"
TAG_COMMIT = "8f1efe0be15ce6672d6c325d45fa3e5b686abf43"
REVIEWED = "8289dfee070ba692111926e8c0a800c5bd8657b6"


def git(*argv):
    return subprocess.check_output(["git", "--no-optional-locks", *argv], cwd=ROOT)


def load(path):
    return json.loads(path.read_bytes())


def packages(data):
    rows = tomllib.loads(data.decode())["package"]
    return sorted((r["name"], r["version"], r["source"], r["checksum"])
                  for r in rows if r.get("source", "").startswith("registry+"))


def baseline():
    assert git("rev-parse", BASE+"^{tree}") == git("rev-parse", TAG_COMMIT+"^{tree}")
    paths = ["crates", ".github", "Cargo.toml", "Cargo.lock", "deny.toml"]
    assert not git("diff", "--name-only", BASE, "--", *paths)
    assert not git("ls-files", "--others", "--exclude-standard", "--", *paths)
    lock = packages((ROOT/"Cargo.lock").read_bytes())
    assert len(lock) == 421 and lock == packages(git("show", REVIEWED+":Cargo.lock"))
    assert git("show", BASE+":deny.toml") == git("show", REVIEWED+":deny.toml")
    inv = load(HERE.parents[1]/"sprint15/preflight/traits/inventory.json")
    counts = collections.Counter(i["kind"] for i in inv["items"]
                                 if i["file"].startswith("crates/ontobase-traits/"))
    assert (counts["trait"], counts["enum"], counts["struct"]) == (10, 29, 103)
    builder, = (i for i in inv["items"] if i["name"] == "OntoBaseBuilder")
    assert len(builder["details"]["fields"]) == 6 and len(inv["methods"]) == 122
    print("PASS base tree, unchanged product, 421 packages, deny, 10/29/103 + 6, 122 methods")


def timings(filename):
    sample = load(HERE/"timing"/filename)
    src = (HERE/"timing/timing.rs").read_bytes().replace(b"\r\n", b"\n")
    assert hashlib.sha256(src).hexdigest() == sample["files"]["timing.rs"]
    assert (sample["warmup"], sample["measured"], sample["seed"]) == (2, 10, 42)
    expected = {"d2-0-t42": 120, "d2-90-t42": 120, "c2-t6": 2040, "c2-t10": 1680}
    assert set(sample["samples"]) == set(expected)
    for name, series in sample["samples"].items():
        assert [x["iteration"] for x in series] == list(range(12))
        fields = collections.defaultdict(list)
        for entry in series:
            m = entry["measurement"]
            assert m["candidates"] == m["granted"] == expected[name]
            if name.startswith("d2"):
                assert [p["trees"] for p in m["projection"]] == [11686, 0, 11685, 1]
            if entry["iteration"] < 2:
                continue
            for key, value in m.items():
                if key.endswith("_ns"):
                    fields[key].append(value)
            for p in m["projection"]:
                for k in ("ns", "drop_ns"):
                    fields[f"projection_{p['p']}_{k}"].append(p[k])
        assert sample["p50_p95_ms"][name] == {
            k: [sorted(v)[i]/1e6 for i in (4, 9)] for k, v in fields.items()}
    print(f"PASS {filename} 4 x (2 + 10) local observations, 11685 ring proofs + 1")
    return (sample["files"], sample["dependencies"], [
        (k, m["point"], m["granted"], m["candidates"],
         [(p["p"], p["counts"], p["trees"]) for p in m["projection"]])
        for k, series in sorted(sample["samples"].items())
        for m in (s["measurement"] for s in series)])


def retrieval():
    data = load(HERE/"multihop/multihop.json")
    cases = data["cases"]
    assert set(cases) == {f"Q{i:03}" for i in range(41, 121)}
    for b in ("256", "512", "1024"):
        records = [x["by_budget"][b] for x in cases.values()]
        assert sum(x["complete"] for x in records) == 30
        assert all(all(match == r["complete"] for match in r["packed"].values()) for r in records)
        summaries = [data["totals"][str(h)]["budgets"][b] for h in (2, 3, 4)]
        assert [s["pcst_complete"] for s in summaries] == [29, 1, 0]
        assert not any(s["graph_missing"] for s in summaries)
        first = {k for k, v in cases.items() if 1 in v["by_budget"][b]["missing_positions"]}
        last = {k for k, v in cases.items() if v["hops"] in v["by_budget"][b]["missing_positions"]}
        assert (len(first), len(last), len(first & last), len(first | last)) == (12, 49, 11, 50)
    assert sum(len(row["packed"]) for c in cases.values() for row in c["by_budget"].values()) == 720
    ann = load(HERE/"ann/replay.json")
    checks = ann["shortlists_equal_to_exhaustive_ordered_topC_and_checked_by_visible_rows"]
    assert checks["10000"] == [35, 640] and sum(v[1] for v in checks.values()) == 3200
    assert (ann["archived_C1"]["matched"], ann["archived_B3"]["pre"]["matched"]) == (1236, 1255)
    assert all(ann["code_scan_model_"+p]["max_gold_rank"] == 14 for p in ("B3", "C1"))
    print("PASS S2 80 x 3, 720 prefixes, ANN 3200 shortlist checks")


def sources(archive):
    experiments = archive/"OntoBase-paper-experiments"
    md = (HERE/"query-audit.md").read_text(encoding="utf8")
    recorded = re.findall(r"\x60(baremetal-stage[12]/[^\x60]+)\x60 \| \x60([a-f0-9]{64})\x60", md)
    assert len(recorded) == 4
    for base, items in [(experiments, recorded), (archive, load(HERE/"ann/replay.json")["inputs_sha256"].items())]:
        for path, sha in items:
            with (base/path).open("rb") as f:
                assert hashlib.file_digest(f, "sha256").hexdigest() == sha, path
    path = experiments/"baremetal-stage1/results"
    d = load(path/"suite-d/d2_overhead_proc.json")["matrix"]
    assert len(d["cells"]) == 108 and d["counts"] == {"ok": 10800}
    for ratio, p50 in zip((0, 25, 50, 90), (132.291, 132.359, 132.085, 132.083), strict=True):
        xs = sorted(t for c in d["cells"] if c["mode"] == "low_priv_authorized_domain"
                    and int(c["ratio"]) == ratio for t in c["samples_ns"])
        assert len(xs) == 900 and round(xs[449]/1e6, 3) == p50
    rdf = load(path/"suite-c/c2/summary.json")["rdf"]
    for name in ("default", "private"):
        assert rdf["input"][name]["sha256"] == load(HERE/"timing/timing.json")["files"][name+".ttl"]
    q = rdf["queries"]
    assert [round(q[f"ontobase-{k}-point"]["all_elapsed"]["p50_ms"], 3)
            for k in ("static", "temporal")] == [32.779, 27.595]
    rows = [json.loads(line) for line in (experiments/"baremetal-stage2/repro/native/retrieval.jsonl").read_bytes().splitlines()]
    rows = [r for r in rows if r["budget"] == 512 and r["id"].startswith("Q")]
    assert len(rows) == len({r["id"] for r in rows}) == 240
    ds = [r["diagnostics"] for r in rows]
    assert all(x["graph_edges"] == x["visible_edges"] for x in ds)
    assert sum(34*x["graph_nodes"]*x["visible_edges"] for x in ds) == 8491067520
    assert round(sorted(x["walk_ms"] for x in ds)[119], 3) == 1035.063
    print("PASS archive fingerprints, 10800 D2 samples, both C2 inputs, 240 Stage 2 rows")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", type=Path)
    args = parser.parse_args()
    if not __debug__:
        parser.error("assertions must be enabled")
    baseline()
    assert timings("timing.json") == timings("repeat.json")
    retrieval()
    if args.archive:
        sources(args.archive)
