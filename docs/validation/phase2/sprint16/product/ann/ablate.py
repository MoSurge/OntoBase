"""Calibration-only diagnostic on an instrumented copy, independent of shipping APIs.

Vary one legacy control at a time. Static entry and beam constants have no public
setter. Recompile a private copy under target, never patch the checkout. No timing
comparison: the instrumented copy reads environment variables.
"""
import argparse
from pathlib import Path
import os
import shutil
import subprocess
import json

from regress import ROOT

DRIVER = r'''
#[test]
fn calibration_only() {
    let real = env::var_os("S16_REAL").unwrap();
    let root = Path::new(&real);
    let mask: RoaringBitmap = (0..N as u32).collect();
    let arm = env::var("S16_PROBE").unwrap();
    let mut b = SearchBudget::default();
    match arm.as_str() {
        "score" => b.max_scores=4096,
        "link" => b.max_links=16_384,
        _ => {}
    }
    for l2 in [true,false] {
        let panel = if l2 {"C1"} else {"B3"};
        let docs = read(&root.join("mrl-doc.f32"),N,l2);
        let q = read(&root.join("mrl-query.f32"),160,l2);
        let index = build(&docs,l2);
        let slot = index.fields().next().unwrap();
        for (i,input) in q.iter().take(32).enumerate() {
            let truth = oracle(&docs,input,l2);
            let res = slot.search(&FieldValue::Dense(input.clone()),&mask,K,b).unwrap();
            let hits = res.hits.iter().filter(|(id,_)| truth.contains(id)).count();
            let ids:Vec<_> = res.hits.iter().map(|p|p.0).collect();
            println!("probe {arm} {panel} {i} {hits} {} {} {} {:?} {:?}",res.scored,res.links,res.reranked,truth,ids);
        }
    }
}
'''


def linked_crates(segment_id, deps):
    fingerprints = deps.parent/".fingerprint"
    info = fingerprints/f"ontobase-segment-{segment_id}"/"lib-ontobase_segment.json"
    for _, name, _, fp in json.loads(info.read_bytes())["deps"]:
        for stamp in fingerprints.glob(f"{name.replace('_','-')}-*/lib-{name}"):
            if int.from_bytes(bytes.fromhex(stamp.read_text().strip()),"little") == fp:
                ident = stamp.parent.name.rsplit("-",1)[1]
                yield name, deps/f"lib{name}-{ident}.rlib"
                break
        else:
            raise RuntimeError(f"missing Release library {name}")


def replace(path, pattern, value):
    data = path.read_text(encoding="utf-8")
    assert data.count(pattern) == 1
    path.write_text(data.replace(pattern, value), encoding="utf-8")


def main(args):
    tmp = args.scratch.resolve()
    assert __debug__ and tmp.is_relative_to((ROOT/"target/s16-ann").resolve())
    tmp.mkdir(parents=True, exist_ok=False)
    deps = Path(os.environ["CARGO_TARGET_DIR"]).resolve()/"release/deps"
    if args.segment_id:
        libs = dict(linked_crates(args.segment_id,deps))
    else:
        build = subprocess.run(["cargo","+1.90.0","build","--release","--locked","--offline",
                                "-p","ontobase-segment","--message-format=json"],
                               cwd=ROOT,stdout=subprocess.PIPE,check=True)
        libs = {}
        for item in map(json.loads,build.stdout.splitlines()):
            if item["reason"]=="compiler-artifact":
                for name in item["filenames"]:
                    if name.endswith(".rlib"):
                        libs[item["target"]["name"]]=Path(name)
    origin = ROOT/"crates/ontobase-segment"
    src = tmp/"src"
    shutil.copytree(origin/"src",src)
    replace(src/"vector/search.rs", "ef.min(64).min((budget.max_scores",
            'ef.min(if std::env::var("S16_PROBE").as_deref()==Ok("entry"){16}else{64}).min((budget.max_scores')
    replace(src/"vector/v3/search.rs","count.saturating_mul(6).max(32)",
            'count.saturating_mul(if std::env::var("S16_PROBE").as_deref()==Ok("beam"){3}else{6}).max(32)')
    rustc = ["rustc","+1.90.0","--edition=2024","-C","opt-level=3","-C","debug-assertions=no",
             "-L","dependency="+str(deps)]
    for name in ("ontobase_id","ontobase_traits"):
        rustc += ["--extern",f"{name}={libs[name]}"]
    for path in sorted((deps.parent/"build").glob("*/out")):
        if any(path.glob("*.lib")) or any(path.glob("*.a")):
            rustc += ["-L","native="+str(path)]
    rlib = tmp/"libontobase_segment_probe.rlib"
    build = [*rustc,"--crate-type=rlib","--crate-name=ontobase_segment_probe",src/"lib.rs","-o",rlib]
    for name in ("blake3","thiserror","anybytes","tantivy"):
        build += ["--extern",f"{name}={libs[name]}"]
    subprocess.run(build,check=True)
    source=(origin/"tests/sprint16_ann.rs").read_text(encoding="utf-8")
    header=source[:source.index("fn run(")].replace(", time::Instant","").replace("SearchBudget, SearchResult,", "SearchBudget,").replace("DenseSearchOptions, ","").replace("Slot, SlotField", "SlotField")
    driver=tmp/"probe.rs"
    driver.write_text(header+DRIVER,encoding="utf-8")
    exe=driver.with_suffix(".exe" if os.name=="nt" else "")
    subprocess.run([*rustc,"--test",driver,"-o",exe,"--extern",f"ontobase_segment={rlib}"],check=True)
    for arm in ("default","entry","beam","link","score"):
        env=dict(os.environ,S16_PROBE=arm,S16_REAL=str(ROOT/"target/phase1/sprint10/real"))
        subprocess.run([exe,"--nocapture"],env=env,check=True)


if __name__=="__main__":
    p=argparse.ArgumentParser()
    p.add_argument("--scratch",type=Path,required=True)
    p.add_argument("--segment-id")
    main(p.parse_args())
