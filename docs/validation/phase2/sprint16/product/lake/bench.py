"""Rebuild the Stage 1 cold fixture with this checkout's typed archive pin.
All generated inputs and databases live below target/s16-lake. No download.
"""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[6]
ARCHIVE = ROOT.parent / "Archive/OntoBase-paper-experiments/baremetal-stage1/b/src"
TARGET = ROOT / "target/s16-build"


def frozen(path, expected):
    src = path.read_bytes()
    if hashlib.sha256(src).hexdigest() != expected:
        raise ValueError(f"source drift at {path.name}")
    return src.decode("utf-8").replace("\r\n", "\n")


def replace(s, before, after):
    if s.count(before) != 1:
        raise ValueError(f"missing or ambiguous {before}")
    return s.replace(before, after)


def harness(root):
    common = frozen(root / "bin/b4.rs", "d5862264fb17127104de361c48145c3bfe18605325bb630c4874a26dd4557566")
    cold = frozen(root / "b4/cold.rs", "e5b5af82c670d666627c2a916a049dd98d085a532962d02b23672a79d7c6e015")
    common = common[:common.index("fn main()")]
    common = common[:common.index("#[path")] + "mod cold;\n" + common[common.index("const TENANT:"):]
    common += r'''
fn main() -> Bench<()> {
    assert!(!cfg!(debug_assertions));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build()?;
    let result = runtime.block_on(cold::run(Path::new(".")))?;
    println!("{}", result);
    Ok(())
}
'''
    # Drop the simulated private Bloom reader and use the versioned host API.
    cold = cold[:cold.index("use parquet_variant")] + cold[cold.index("const TABLE:"):]
    cold = replace(cold, "panel(&f.store, p, name, &ids)?", "panel(&f, p, name, &ids).await?")
    cold = replace(cold, 'panel(&f.store, &e4, "E4_scaled", &ids)?',
                    'panel(&f, &e4, "E4_scaled", &ids).await?')
    cold = replace(cold, "fn panel(store: &LocalStorage,", "async fn panel(f: &Fixture,")
    cold = replace(cold, "    let standard =", r'''
    let store = &f.store;
    let mut ctx = f.ctx.clone();
    ctx.snapshot.commit = receipt.source.head;
    let limits = BundleLimits { max_objects: 1024, max_bytes: 16<<20, max_chunk_bytes: 64<<10 };
    let ttl = Duration::from_secs(60);
    let generation=std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1));
    let start = Instant::now();
    let pin = f.db.pin_lake_archive(&ctx, store, limits, ttl, generation.clone()).await?;
    let first_pin_ns = ns(start);
    let standard =''')
    cold = cold[:cold.index('                    "pinned" => {')] + r'''
                    "pinned" => pin.might_match(
                        &ctx, TABLE, 1, None, &WarmValue::Binary(key.to_vec())
                    ).await?,
''' + cold[cold.index('                    _ => return Err("unknown mode"'):]
    cold = replace(cold, "                let (matched, groups", """                let hint_ns = ns(t);
                let (matched, groups""")
    cold = replace(cold, '"ns":dt,"matched":matched,', '"ns":dt,"matched":matched,"hint_ns":hint_ns,"pass":pass,')
    cold = replace(cold, 'let hint = if mode != "off"', 'let hint = if mode == "public"')
    cold = replace(cold, '        json!({"name":name', '''        json!({"name":name,"first_pin_ns":first_pin_ns,
        "detached_probes":100,"detached_pruned":pruned,"reuse":reuse''')
    cold = replace(cold, '    Ok(\n        json!({"name":name', r'''
    let mut reuse = Vec::new();
    for count in [1usize,10,100] {
        for repeat in 0..10 {
            let started = Instant::now();
            let held = f.db.pin_lake_archive(&ctx, store, limits, ttl, generation.clone()).await?;
            let fixed = ns(started);
            let mut hits = 0;
            for i in 0..count {
                let key = FactId::new(TENANT.0,1_000_000+(repeat*100+i) as u64)?.to_be_bytes();
                let b = held.might_match(&ctx,TABLE,1,None,&WarmValue::Binary(key.to_vec())).await?;
                if b {
                    hits += 1;
                    assert_eq!(scan(&data,&key)?.0,0);
                }
            }
            let end = ns(started);
            reuse.push(json!({"count":count,"repeat":repeat,"pin_ns":fixed,"total_ns":end,"fp":hits}));
        }
    }
    // Make all portable input paths inaccessible, including the directory
    // itself. A fallback 'maybe' would fail the strict pruning comparison.
    let detached = dir.with_extension("held");
    fs::rename(dir, &detached)?;
    let mut pruned=0;
    for sample in samples.iter().filter(|x| x["hit"]==false && x["mode"]=="pinned").take(100) {
        let key = FactId::new(TENANT.0,sample["id"].as_u64().ok_or("id")?)?.to_be_bytes();
        let answer = pin.might_match(&ctx, TABLE, 1, None, &WarmValue::Binary(key.to_vec())).await?;
        assert_eq!(sample["pass"],answer);
        pruned+=usize::from(!answer);
    }
    assert!(pruned>0);
    assert!(store.lake_might_match(receipt,TABLE,1,None,&WarmValue::U64(0)).is_err());
    fs::rename(detached,dir)?;
    Ok(
        json!({"name":name''')
    return common, cold


def summarize(raw):
    assert (raw["seed"], raw["warmup_per_cell"], raw["samples_per_cell"]) == (42,20,120)
    assert len(raw["panels"]) == 4
    def p50p95(ns):
        values = sorted(ns)
        return [values[math.ceil(q*len(values))-1]/1000 for q in (.5, .95)]
    output = {}
    for p in raw["panels"]:
        assert p["table"]=="facts_stated" and p["field"]=="fact_id"
        assert len(bytes.fromhex(p["root"])) == 32
        result = {"pin_us": p["first_pin_ns"]/1000, "rows": p["rows"], "arms": {},
                  "detached": [p["detached_pruned"], p["detached_probes"]]}
        assert p["detached_probes"] == 100
        assert 0 < p["detached_pruned"] <= p["detached_probes"]
        assert len(p["queries"]) == 720 and len(p["reuse"]) == 30
        assert {(r["count"],r["repeat"]) for r in p["reuse"]} == {
            (n, i) for n in (1, 10, 100) for i in range(10)
        }
        assert all(0 < r["pin_ns"] <= r["total_ns"] for r in p["reuse"])
        for hit in (False,True):
            for mode in ("off","public","pinned"):
                samples = [r for r in p["queries"] if r["mode"] == mode and r["hit"] == hit]
                assert len(samples) == 120
                assert {r["trial"] for r in samples} == set(range(120))
                assert all(r["matched"] == int(hit) for r in samples)
                assert all(r["pass"] or not hit for r in samples)
                assert all(0 <= r["hint_ns"] <= r["ns"] and r["ns"] > 0 for r in samples)
                for r in samples:
                    assert r["portable_verify_bytes"] == (p["portable_total_bytes_per_public_verification"]
                                                          if mode == "public" else 0)
                    assert r["puffin_bytes"] == (p["puffin_bytes"] if mode == "public" else 0)
                    assert r["parquet_bytes"] == p["parquet_bytes"] * int(r["pass"])
                    assert r["decoded_rows"] == p["rows"] * int(r["pass"])
                    assert r["all_bytes"] == r["parquet_bytes"] + r["puffin_bytes"] + r["portable_verify_bytes"]
                if mode == "pinned":
                    assert all(r["portable_verify_bytes"] == r["puffin_bytes"] == 0 for r in samples)
                result["arms"][mode+("-hit" if hit else "-miss")] = dict(
                    n=len(samples), probe_us=p50p95(r["hint_ns"] for r in samples),
                    total_us=p50p95(r["ns"] for r in samples),
                    false_negative=sum(not r["pass"] and hit for r in samples),
                    false_positive=None if mode=="off" or hit else sum(r["pass"] for r in samples))
        assert [(x["id"], x["pass"]) for x in p["queries"] if x["mode"]=="public"] == [
            (x["id"], x["pass"]) for x in p["queries"] if x["mode"]=="pinned"]
        result["amortized_us"] = {str(k):p50p95(r["total_ns"]/k for r in p["reuse"] if r["count"]==k)
                                  for k in (1, 10, 100)}
        output[p["name"]] = result
    assert list(output)==["E1","E2","E3","E4_scaled"]
    assert [(x["snapshot"], x["rows"]) for x in raw["panels"]] == [(8,1),(11,3),(14,2),(17,2050)]
    assert len({x["root"] for x in raw["panels"]}) == 4
    return output


def run(src, out):
    scratch = ROOT/"target/s16-lake"
    scratch.mkdir(exist_ok=True)
    env = dict(os.environ, CARGO_TARGET_DIR=str(TARGET), CARGO_INCREMENTAL="0",
               PYO3_NO_PYTHON="1", CARGO_NET_OFFLINE="true")
    with tempfile.TemporaryDirectory(dir=scratch) as d:
        tmp = Path(d)
        env.update(TEMP=d,TMP=d,TMPDIR=d)
        common, cold = harness(src)
        (tmp/"src").mkdir()
        (tmp/"src/main.rs").write_text(common,encoding="utf8")
        (tmp/"src/cold.rs").write_text(cold,encoding="utf8")
        manifest = """[workspace]
resolver = "3"
[package]
name = "s16-lake-bench"
version = "0.0.0"
edition = "2024"
[dependencies]
blake3="1"
tokio={version="1",features=["rt","time"]}
serde_json="1"
parquet={version="=58.4.2",default-features=false,features=["arrow"]}
"""
        for n in ("traits","id","metamodel","reasoner","runtime","storage-local"):
            path = (ROOT/"crates"/f"ontobase-{n}").as_posix()
            manifest += f'ontobase-{n}={{ path="{path}" }}\n'
        (tmp/"Cargo.toml").write_text(manifest,encoding="utf8")
        lock = (ROOT/"Cargo.lock").read_bytes()
        (tmp/"Cargo.lock").write_bytes(lock)
        cargo = ["cargo","+1.90.0"]
        subprocess.run(cargo+["metadata","--offline","--format-version=1"],cwd=tmp,
                       env=env,stdout=subprocess.DEVNULL,check=True)
        def registry(data):
            return {(p['name'],p['version'],p['checksum']) for p in tomllib.loads(data.decode())['package'] if 'source' in p}
        assert registry((tmp/"Cargo.lock").read_bytes()) <= registry(lock)
        subprocess.run(cargo+["build","--release","--locked","--offline"],cwd=tmp,env=env,check=True)
        exe = TARGET/"release"/("s16-lake-bench.exe" if os.name=="nt" else "s16-lake-bench")
        raw=json.loads(subprocess.check_output([exe],env=env,cwd=tmp))
        summary=summarize(raw)
        out.mkdir(exist_ok=True,parents=True)
        (out/"samples.json").write_text(json.dumps(raw,separators=(",",":"))+"\n",encoding="utf8")
        (out/"summary.json").write_text(json.dumps(summary,indent=2)+"\n",encoding="utf8")
        print(json.dumps(summary))


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("enable assertions")
    args=argparse.ArgumentParser()
    args.add_argument("--source",type=Path,default=ARCHIVE)
    args.add_argument("--verify",action="store_true")
    args.add_argument("--output",type=Path,default=ROOT/"target/s16-lake/results")
    opts=args.parse_args()
    if opts.verify:
        directory=Path(__file__).parent
        summary=summarize(json.loads((directory/"samples.json").read_bytes()))
        assert summary==json.loads((directory/"summary.json").read_bytes())
        safety = (directory/"safety.log").read_text(encoding="utf8")
        assert "test result: ok. 1 passed" in safety and "exit_code=0" in safety
        negative = (directory/"deserialize.log").read_text(encoding="utf8")
        assert "exit_code=0" in negative and "exit_code=1" in negative
        assert "error[E0277]" in negative and "PinnedLakeArchive" in negative
        print("E1-E4: 2880 measured, 480 pinned hits, zero false negatives, 400 detached probes")
    else:
        output=opts.output.resolve()
        if not output.is_relative_to((ROOT/"target/s16-lake").resolve()):
            raise ValueError("outputs must be in target/s16-lake")
        run(opts.source.resolve(),output)
