"""Recompute the original Sprint 10 MUVERA gates and compare to the frozen control rows."""
import argparse
import collections
import csv
import gzip
import hashlib
import json
import math
from pathlib import Path

HERE = Path(__file__).resolve().parent
BASE = HERE.parents[2]/"sprint15/product/benchmarks/multimodal"
ARMS = ("synthetic-multi","real-multi")
RATES = ("5","10","50","250","1000")


def load(path):
    return json.loads(path.read_bytes())


def rows(path):
    with gzip.open(path, "rt", encoding="utf-8") as stream:
        return list(csv.DictReader(stream,delimiter="\t"))


def check(root):
    if not __debug__:
        raise RuntimeError("enable assertions")
    raw = load(root/"inputs.json")
    assert raw["sha256"] == load(root/"after.json")
    known = load(BASE/"environment.json")["input_sha256"]
    assert len(raw["sha256"]) == 12
    for k, v in raw["sha256"].items():
        assert known[k] == v
    status = load(root/"status.json")
    assert set(status) == set(ARMS)
    failed = False
    for arm in ARMS:
        folder = root / arm
        env = load(folder/"environment.json")
        assert env["root_seed"] == 42 and env["cargo_profile"] == "release"
        assert env["rustc"].startswith("rustc 1.90.0 ") and env["search_threads"] == 1
        assert env["muvera_override"] is None and env["muvera_budget_override"] is None
        assert len(env["input_sha256"]) == 6
        for k,v in env["input_sha256"].items():
            assert raw["sha256"][k] == v
        spec = env["measured_slots"][arm]
        assert spec["muvera"] == [16,4,32,172,170,1536]
        assert spec["budget"] == [8192,65536,1536]
        assert spec == load(BASE/"environment.json")["measured_slots"][arm]
        recorded = load(folder/"summary.json")[arm]
        assert recorded["process"]["exit_code"] == 0
        assert recorded["process"]["peak_rss_bytes"] > 0
        for field in ("coarse_bytes","raw_bytes","oseg_bytes","section_payload_bytes"):
            assert recorded[field] == load(BASE/"summary.json")[arm][field]
        tsv = folder/f"{arm}.tsv.gz"
        assert hashlib.sha256(gzip.decompress(tsv.read_bytes())).hexdigest() == recorded["query_tsv_sha256"]
        data = rows(tsv)
        old = rows(BASE/tsv.name)
        assert len(data) == len(old) == 3200
        grouped = collections.defaultdict(list)
        for obs, control in zip(data,old):
            assert set(obs) == set(control)
            for key in obs.keys() - {"ann_us","exact_us","max_score_error_ratio"}:
                assert obs[key] == control[key], (arm,key,obs["q"],obs["rate_pm"])
            assert float(obs["max_score_error_ratio"]) <= 1e-5
            assert obs["exact_order_ok"] == "1" and obs["exact_top10"] == obs["oracle_top10"]
            grouped[obs["rate_pm"]].append(obs)
        assert set(grouped) == set(RATES)
        violations = []
        for pm in RATES:
            group = grouped[pm]
            stats = recorded["rates_per_mille"][pm]
            assert len(group)==640
            assert {(int(x["q"]),int(x["round"])) for x in group} == {(q,r) for q in range(32,160) for r in range(5)}
            recall = sum(int(x["matches"]) for x in group) / 6400
            assert math.isclose(stats["recall"],recall)
            assert recall >= .95
            p95 = {}
            for metric in ("ann","exact"):
                samples = sorted(int(x[f"{metric}_us"]) for x in group)
                for p in (50,95):
                    assert samples[math.ceil(len(samples)*p/100)-1]/1000 == stats[f"{metric}_p{p}_ms"]
                p95[metric] = samples[607]
            gain = p95["exact"]/max(1,p95["ann"])
            assert gain == stats["p95_speedup"]
            if int(pm) >= 50 and gain < 2:
                violations.append(pm)
            print(f"{arm} {int(pm)/10:g}% n=640 recall={recall:.5f} "
                  f"p95_ms={p95['ann']/1000:.3f}/{p95['exact']/1000:.3f} speedup={gain:.3f}x")
        gates = load(folder/"gates.json")
        assert len(violations) == len(gates["violations"]) and bool(status[arm]) == bool(violations)
        failed = failed or bool(violations)
    if failed:
        raise SystemExit("speed gate missed")


if __name__=="__main__":
    p = argparse.ArgumentParser()
    p.add_argument("folder",nargs="?",type=Path,default=HERE/"speed")
    check(p.parse_args().folder)
