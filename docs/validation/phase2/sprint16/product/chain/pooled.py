"""Supplemental timing. Fixed sequence FB, BF, FB, BF, always the same exe.

The original idle block FB remains the prespecified acceptance run. The three
extra blocks were requested after viewing its latency; they cannot replace it.
"""
import argparse
import gzip
import json
from pathlib import Path

from native import ENV, ROOT, TMP, HERE, dump, run, sha
from score import BUDGETS, jsonl, pct

ORDER = (("frozen","blind"),("blind","frozen")) * 2
RAW = HERE/"pairs.json.gz"
SUMMARY = HERE/"pooled.json"


def repeat(archive):
    exe = ROOT/"target/s16-build/release/stage2-native.exe"
    freeze = json.loads((TMP/"freeze.json").read_bytes())
    assert sha(exe)==freeze["binary"]
    ENV["DOMAIN"]="stable"
    for block,tasks in enumerate(ORDER[1:],2):
        for name in tasks:
            source=TMP/"blind" if name=="blind" else archive/"OntoBase-paper-experiments/baremetal-stage2/repro/dataset"
            label=f"block{block}-{name}"
            run([str(exe),str(source),str(TMP/label)],label+".log")


def measure(capture):
    primary = json.loads(gzip.decompress((HERE/"cases.json.gz").read_bytes()))
    if capture:
        data = {f"block{i}-{name}":jsonl(TMP/f"block{i}-{name}/retrieval.jsonl")
            for i,tasks in enumerate(ORDER[1:],2) for name in tasks}
        RAW.write_bytes(gzip.compress(json.dumps(data,separators=(",",":"),allow_nan=False).encode(),compresslevel=8,mtime=0))
    else:
        data = json.loads(gzip.decompress(RAW.read_bytes()))
    out = {"exe":primary["freeze"]["binary"],"order":ORDER,
           "pairs_sha256":sha(RAW),"primary_sha256":sha(HERE/"cases.json.gz"),
           "same_non_timing_fields":0,"control_queries_excluded_per_block":40,"runs":{}}
    for name in ORDER[0]:
        initial=primary[name]["runs"]["stable"]
        assert len(initial)==280*3*2
        blocks=[initial]+[data[f"block{i}-{name}"] for i in range(2,5)]
        for later in blocks[1:]:
            for a,b in zip(initial,later,strict=True):
                for key,value in b.items():
                    if key=="diagnostics":
                        for k,v in value.items():
                            if not k.endswith("_ms"):
                                assert a[key][k]==v
                    elif key!="latency_ms":
                        assert a[key]==value
                assert "pcst_blake3" in b["diagnostics"] and len(b["ids"]) == len(a["ids"])
                out["same_non_timing_fields"]+=1
        for guided in [False,True]:
            arm=name+"-"+("guided" if guided else "default")
            out["runs"][arm]={}
            for budget in BUDGETS:
                def stats(rows):
                    sel=[r for r in rows if r["budget"]==budget and r["hints"]==guided and r["diagnostics"]["role"]=="public"]
                    warm=[r for r in sel if r["hits"]>=2 and r["fills"]==0]
                    return dict(all_latency=pct([r["latency_ms"] for r in sel]),
                                both_cached=pct([r["latency_ms"] for r in warm]))
                summary=stats(r for block in blocks for r in block)
                assert summary["all_latency"]["n"]==960 and summary["both_cached"]["n"]==716
                summary["blocks"]=[stats(block) for block in blocks]
                out["runs"][arm][str(budget)]=summary
                print(arm,budget,summary["both_cached"],summary["all_latency"])
    assert out["same_non_timing_fields"]==10080
    if capture:
        dump(SUMMARY,out)
    else:
        assert json.loads(json.dumps(out))==json.loads(SUMMARY.read_bytes())


if __name__=="__main__":
    if not __debug__:
        raise RuntimeError("Enable assertions")
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive",type=Path,default=Path("../Archive"))
    parser.add_argument("task",choices=["run","record","verify"])
    args=parser.parse_args()
    if args.task=="run":
        repeat(args.archive.resolve())
    else:
        measure(args.task=="record")
