"""Replay each distinct Sprint 10 (slot, filter, query) against frozen independent f64 truth.

Generate an isolated correctness-only driver from the production benchmark's original
input, mask, OSEG encoding, witness and budget setup. No speed claims or retuning.
"""
import argparse
import csv
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess

HERE = Path(__file__).resolve().parent
BASE = HERE.parents[2] / "sprint15/product/benchmarks/multimodal"
ROOT = HERE.parents[5]
SLOTS = ["real-multi", "synthetic-multi", "real-768", "real-256", "real-512"]
FIELDS = ("model rate_pm q visible matches coarse10 coarse_c scored links reranked "
          "ann_token_dots ann_raw_bytes brute_token_dots route hits ordered_hits "
          "oracle_top10 coarse_ids candidate_limit brute_raw_bytes").split()
DRIVER = r'''
    assert!(!ci && !calibration && !diagnostics && queries.len()==160);
    let mut log = BufWriter::new(fs::File::create_new(output.join("observations.tsv")).unwrap());
    for rate in RATES {
        let size = n * rate / 1000;
        let cap = field.spec.rerank_limit(size).min(budget.max_rerank).min(budget.max_scores);
        for qi in 32..160 {
            let filter = &masks[qi*n..qi*n+size];
            let mask = &granted & filter.iter().copied().collect::<RoaringBitmap>();
            let q = &queries[qi];
            assert_eq!(mask.len(), size as u64);
            let (res, shortlist) = field.search_with_candidates(q, &mask, K, budget).unwrap();
            let mut reference: Vec<_> = filter.iter().map(|&i|(i,truth[qi*n+i as usize])).collect();
            ordered(&mut reference);
            reference.truncate(K);
            let direct;
            let coarse = if size <= cap {
                direct = field.candidates(q, &mask, cap, budget).unwrap();
                &direct.hits
            } else { &shortlist };
            assert!(res.scored <= budget.max_scores && res.links <= budget.max_links && res.reranked <= cap);
            assert_eq!(res.reranked, shortlist.len());
            let read_tokens: usize = shortlist.iter().map(|&(id, _)| lengths[id as usize]).sum();
            let all_tokens: usize = filter.iter().map(|&id| lengths[id as usize]).sum();
            writeln!(log,"{model}\t{rate}\t{qi}\t{size}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:?}\t{}\t{}\t{}\t{}\t{cap}\t{}",
                overlap(&res.hits,&reference), overlap(&coarse[..coarse.len().min(K)],&reference),overlap(coarse,&reference),
                res.scored,res.links,res.reranked,read_tokens*qlens[qi],read_tokens*dims*4,all_tokens*qlens[qi],
                res.route,res.hits.len(),row_list(&res.hits),row_list(&reference),row_list(coarse),all_tokens*dims*4).unwrap();
        }
        log.flush().unwrap();
        println!("model={model} per_mille={rate} n=128");
    }
}
'''


def compile_driver(args, source):
    driver = args.scratch / "driver.rs"
    driver.write_text(source, encoding="utf-8")
    binary = args.scratch / ("driver.exe" if os.name == "nt" else "driver")
    deps = Path(os.environ["CARGO_TARGET_DIR"]).resolve() / "release/deps"
    cmd = ["rustc", "+1.90.0", "--edition=2024", "--test", str(driver), "-C", "opt-level=3",
           "-C", "debug-assertions=no", "-L", "dependency=" + str(deps), "-o", str(binary)]
    names = ("ontobase_segment", "ontobase_id", "ontobase_traits")
    if not args.rlibs:
        cargo = subprocess.run(["cargo", "+1.90.0", "build", "--release", "--locked", "--offline",
                                "-p", "ontobase-segment", "--message-format=json"],
                               cwd=ROOT, stdout=subprocess.PIPE, check=True)
        artifacts = {}
        for row in cargo.stdout.splitlines():
            item = json.loads(row)
            if item["reason"] != "compiler-artifact" or item["target"]["name"] not in names:
                continue
            for raw in item["filenames"]:
                if raw.endswith(".rlib"):
                    artifacts[item["target"]["name"]] = Path(raw).stem.rsplit("-",1)[1]
        args.rlibs = [artifacts[name] for name in names]
    for name, version in zip(names, args.rlibs):
        lib = deps / f"lib{name}-{version}.rlib"
        assert lib.is_file(), lib
        cmd.extend(["--extern", f"{name}={lib}"])
    for path in sorted((deps.parent / "build").glob("*/out")):
        if any(path.glob("*.lib")) or any(path.glob("*.a")):
            cmd.extend(["-L", "native=" + str(path)])
    subprocess.run(cmd, check=True)
    return binary


def run(args):
    args.scratch = args.scratch.resolve()
    assert args.scratch.is_relative_to((ROOT / "target/s16-ann").resolve())
    args.scratch.mkdir(parents=True, exist_ok=False)
    src = ROOT / "crates/ontobase-segment/tests/sprint10_retrieval.rs"
    prefix, sep, _ = src.read_text(encoding="utf-8").partition("    let (first, end, rounds) =")
    assert sep
    binary = compile_driver(args, prefix + DRIVER)
    for slot in SLOTS:
        src, model = slot.split("-")
        folder = args.scratch / slot
        folder.mkdir()
        env = {k: v for k, v in os.environ.items() if not k.startswith("ONTOBASE_S10_")}
        env.update(ONTOBASE_S10_DATA=str(ROOT / "target/phase1/sprint10" / src),
                   ONTOBASE_S10_OUTPUT=str(folder), ONTOBASE_S10_MODEL=model)
        print("replay", slot, flush=True)
        result = subprocess.run([binary, "--ignored", "--exact", "multimodal_filtered_retrieval",
                                 "--nocapture"], env=env, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, text=True)
        (folder / "run.log").write_text(result.stdout + f"exit={result.returncode}\n", encoding="utf-8")
        print(result.stdout, flush=True)
        result.check_returncode()


def check(scratch, archived=False):
    report = {}
    for slot in SLOTS:
        log = (scratch / slot / ("run.txt" if archived else "run.log")).read_text(encoding="utf-8")
        assert log.strip().endswith("exit=0") and "1 passed" in log
        old_log = (BASE / f"{slot}.log").read_text(encoding="utf-8")
        def metadata(lines):
            return [re.sub(r" build_s=[\d.]+", "", line) for line in lines.splitlines()
                    if "coarse_bytes=" in line or line.startswith(("persisted_", "request_budget=", "geometry="))]
        assert metadata(old_log) == metadata(log) and len(metadata(log)) >= 3
        path = scratch / slot / "observations.tsv"
        records = {}
        totals = {}
        if archived:
            normalized = gzip.decompress(path.with_suffix(".tsv.gz").read_bytes())
        else:
            normalized = path.read_text(encoding="utf-8").encode()
        with io.StringIO(normalized.decode("utf-8")) as file:
            for obs in csv.DictReader(file, delimiter="\t", fieldnames=FIELDS):
                key = (obs["rate_pm"], obs["q"])
                assert key not in records and None not in obs and None not in obs.values()
                records[key] = (obs, set())
                group = totals.setdefault(obs["rate_pm"], dict.fromkeys(
                    ["matches", "hits", "scored", "links", "reranked", "ann_raw_bytes", "brute_raw_bytes"], 0))
                for k in group:
                    group[k] += int(obs[k])
        assert set(records) == {(str(pm), str(q)) for pm in [5,10,50,250,1000] for q in range(32,160)}
        tsv = BASE / f"{slot}.tsv.gz"
        with gzip.open(tsv, "rt", encoding="utf-8") as file:
            for old in csv.DictReader(file, delimiter="\t"):
                fresh, rounds = records[old["rate_pm"], old["q"]]
                assert old["round"] not in rounds and old["exact_order_ok"] == "1"
                rounds.add(old["round"])
                for k in FIELDS:
                    assert old[k] == fresh[k], (slot, k, old[k], fresh[k])
        assert all(rounds == set("01234") for _, rounds in records.values())
        for counts in totals.values():
            assert counts["hits"] == 1280
            counts["recall"] = counts["matches"] / counts["hits"]
            if slot.endswith("multi"):
                assert counts["recall"] >= .95
        report[slot] = dict(observations=len(records), reference_rounds=5, mismatches=0,
                            metadata=metadata(log), sha256_lf_tsv=hashlib.sha256(normalized).hexdigest(),
                            reference_gz_sha256=hashlib.sha256(tsv.read_bytes()).hexdigest(), per_mille=totals)
    return report


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("enable assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rlibs", nargs=3, metavar=("SEGMENT","ID","TRAITS"))
    parser.add_argument("--scratch", type=Path, required=True)
    args = parser.parse_args()
    run(args)
    data = check(args.scratch)
    (args.scratch / "functional.json").write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
    print("Verified 3,200 distinct queries against 16,000 archived reference rows.")
