"""Score only after native retrieval is complete. No retrieval process loads gold."""
import argparse
from collections import Counter
from functools import lru_cache
from pathlib import Path
import gzip
import hashlib
import json
import math
import struct
import sys
from native import TMP, HERE, BLIND, dump, sha
from tokenizer import Tokenizer, check

sys.path.insert(0, str(HERE.parents[1]/"preflight/multihop"))
from replay import Graph, SCALE, dot

BUDGETS = (256, 512, 1024)


def jsonl(path):
    return [json.loads(line) for line in path.read_bytes().splitlines()]


def pct(values):
    data = sorted(values)
    if not data:
        return {"n":0}
    return dict(n=len(data), **{f"p{p}_ms":data[math.ceil(len(data)*p/100)-1] for p in (50,95,99)})


def pack(ids, budget, docs, reserve, counter):
    # A preferred path is admitted atomically before the ordinary ranked suffix.
    # This driver supplies at most one path. The native cost always includes proofs.
    kept = []
    count = 0
    ctx = ""
    for item in ids:
        line = "["+item+"] "+docs[item]["text"]
        trial = ctx + ("\n" if ctx else "") + line
        n = counter(trial)
        if n>budget:
            break
        ctx = trial
        count = n
        kept.append(item)
    if len(kept)<reserve:
        return [], 0
    assert count<=budget
    return kept,count


def ppr_receipt(entry, inpath):
    # Reconstruct all S2 terminal ranks outside the timed executable. Retain
    # just the restart coefficients needed to verify the replay after cleanup.
    docs = {d["id"]:d for d in entry["corpus"]["docs"]}
    graph = Graph(docs)
    qs = entry["corpus"]["questions"]
    if inpath is not None:
        read = lambda f: list(struct.iter_unpack("<768f",(inpath/f).read_bytes()))
        vectors = dict(zip(docs,read("docs.f32"),strict=True))
        queries = read("queries.f32")
        assert len(queries)==len(qs)
    runs = {}
    for mode,rows in entry["runs"].items():
        for r in rows:
            runs.setdefault(r["id"],[]).append(r)
    out = {}
    for j,q in enumerate(qs):
        if q["slice"]!=2:
            continue
        qid = q["id"]
        assert (q["epoch"],q["t"],q["role"])==(3,225,"public")
        seeds = runs[qid][0]["diagnostics"]["cosine_seeds"]
        if inpath is not None:
            all_cos = {i:dot(queries[j],vectors[i]) for i in graph.live}
            assert sorted((i for i,v in all_cos.items() if v>0),key=lambda i:-all_cos[i])[:8]==seeds
            cos = {i:all_cos[i] for i in seeds}
        else:
            cos = entry["ppr"][qid]["cos"]
        root = graph.ix[q["anchor"]]
        mass,iters = graph.ppr(root,cos,seeds,.75)
        ranks = sorted(range(graph.n),key=lambda v:(-mass[v],v))
        prize = [math.floor(x*SCALE+.5) for x in mass]
        for r in runs[qid]:
            assert r["diagnostics"]["cosine_seeds"] == seeds
            reached = {root}
            for i in r["ids"]:
                reached.update(graph.ends[i])
            assert sum(prize[i] for i in reached) == r["diagnostics"]["pcst_prize"]
        chain = [root]
        for edge in entry["gold"][qid]["support"]:
            a,b = graph.ends[edge]
            assert chain[-1]==a
            chain.append(b)
        out[qid] = dict(cos=cos,iters=iters,edges=len(graph.live),
            ranks=[1+ranks.index(i) for i in chain],prizes=[prize[i] for i in chain])
    assert len(out)==80
    if inpath is None:
        assert entry["ppr"]==out
    entry["ppr"]=out


def check_arm(data, gold, rows, tok, fallback, refer, strict):
    docs = {d["id"]:d for d in data["docs"]}
    qs = {q["id"]:q for q in data["questions"]}
    assert len(rows)==len(qs)*3 and set(rows)=={(q,b) for q in qs for b in BUDGETS}
    markers = {marker for g in gold.values() for marker in g["bait_markers"]}
    assert len(markers)==80
    expired = Counter()
    leaks = Counter()
    temporal = Counter()
    for (qid,b), r in rows.items():
        q = qs[qid]
        d = r["diagnostics"]
        ids = r["ids"]
        assert r["id"] == qid and r["budget"] == b
        assert d["at"]==q["t"] and d["role"]==q["role"] and d["epoch"]==q["epoch"] and d["root"]==q["anchor"]
        assert d["active_slots"]==60 and d["solver"]=="Feasible"
        assert 0<d["pcst_bytes"]<=d["byte_budget"]==180+8*b
        assert d["pcst_nodes"]==len(ids)+1 and len(ids)==len(set(ids))
        allowed = [x for x in docs.values() if x["epoch"]<=q["epoch"] and
                   (x["acl"]=="public" or q["role"]=="privileged")]
        visible = {x["id"] for x in allowed if x["start"]<=q["t"] and
                   (x["end"] is None or q["t"]<x["end"] or x["managed"] and x["epoch"]==q["epoch"])}
        assert d["history_rows"]==len(allowed)
        assert d["graph_edges"]==len(visible)==d["visible_edges"]
        assert d["graph_nodes"]==len({docs[i][k] for i in visible for k in ("s","o")})
        assert set(d["cosine_seeds"])<=visible and len(d["cosine_seeds"])<=8
        assert set(ids)<=visible
        reached = {q["anchor"]}
        for i, edge in zip(ids, r["endpoints"],strict=True):
            x = docs[i]
            assert edge==[x["s"],x["p"],x["o"]]
            assert (x["s"] in reached) != (x["o"] in reached)
            reached.update([x["s"],x["o"]])
        if q["role"]=="public":
            text = "\n".join(i+" "+docs[i]["text"] for i in ids)
            leaks[b] += any(m in text for m in markers)
        if strict:
            base = refer[qid,b]
            assert ids == base["ids"] and r["endpoints"]==base["endpoints"]
            for k in ("graph_nodes","graph_edges","pcst_nodes","pcst_prize","pcst_bytes","cosine_seeds",
                      "history_rows","active_slots","visible_edges","commit","resolved_blake3","pcst_blake3","evidence_digest"):
                assert d[k]==base["diagnostics"][k], (qid,b,k)
        if fallback:
            assert (r["hits"],r["fills"])==(0,0)
        kept,n = pack(ids,b,docs,r.get("reserved",0),tok)
        # Independently repeat packing under a strict UTF-8-byte vocabulary.
        # This is a lower bound check, not an M24 tokenizer measurement.
        safe, size = pack(ids,b,docs,r.get("reserved",0),lambda s:len(s.encode()))
        prefix = "\n".join("["+i+"] "+docs[i]["text"] for i in ids[:r.get("reserved",0)])
        gt = gold[qid]["support"]
        measured = dict(kept=len(kept), context_tokens=n,
                        utf8_control_size=size, utf8_first_chain=len(prefix.encode()),
                        utf8_complete=bool(gt) and set(gt)<=set(safe),
                        complete_native=bool(gt) and set(gt)<=set(ids),
                        complete=bool(gt) and set(gt)<=set(kept))
        for k, value in measured.items():
            assert k not in r or r[k]==value
            r[k] = value
        if q["role"]=="privileged":
            assert r["complete"]
        if q["slice"]==3:
            temporal[b] += 1
            expired[b] += [i for i in ids if docs[i]["managed"] and docs[i]["s"]==q["anchor"]] != gt
    results = {}
    for b in BUDGETS:
        main = [r for (qid, budget),r in rows.items() if budget==b and qs[qid]["role"]=="public"]
        control = [r for (qid,budget),r in rows.items() if budget==b and qs[qid]["role"]=="privileged"]
        assert len(main)==240 and len(control)==40
        assert temporal[b]==60 and expired[b]==leaks[b]==0
        s2 = [r for r in main if qs[r["id"]]["slice"]==2]
        warm = [r for r in main if r.get("hits",0)>=2 and not r["fills"]]
        assert len(s2)==80
        by_hop={}
        for hop,n in [(2,30),(3,30),(4,20)]:
            subset=[r for r in s2 if qs[r["id"]]["hops"]==hop]
            assert len(subset)==n
            by_hop[hop]=dict(n=n,native=sum(r["complete_native"] for r in subset),packed=sum(r["complete"] for r in subset))
        results[str(b)]=dict(
            n=240,complete80=sum(r["complete"] for r in s2),hop=by_hop,
            utf8_control80=sum(r["utf8_complete"] for r in s2),
            max_chain_bytes=max(r["utf8_first_chain"] for r in s2),
            native_complete80=sum(r["complete_native"] for r in s2),
            s3_expired=expired[b],s3_n=temporal[b],leak=leaks[b],
            control=[sum(r["complete"] for r in control),len(control)],
            all_latency=pct([r["latency_ms"] for r in main]),
            both_cached=pct([r["latency_ms"] for r in warm]),
            cold=pct([r["latency_ms"] for r in main if r.get("fills")==2]),
            partial=pct([r["latency_ms"] for r in main if r.get("fills")==1]),
            state=sorted(Counter(f"{r.get('hits',0)}h{r.get('fills',0)}f" for r in main).items()),
            stages={k:pct([r["diagnostics"][k] for r in main]) for k in main[0]["diagnostics"] if k.endswith("_ms")},
            stages_cached={k:pct([r["diagnostics"][k] for r in warm]) for k in main[0]["diagnostics"] if k.endswith("_ms")},
        )
    return results


def evaluate(archive, capture):
    stage=archive/"OntoBase-paper-experiments/baremetal-stage2"
    tokenizer=Tokenizer(archive)
    tok=lru_cache(maxsize=32768)(tokenizer)
    try:
        counts=check(tok,stage)
        content = {}
        for family,inpath in [("frozen",stage/"repro/dataset"),("blind",TMP/"blind")]:
            if capture:
                content[family] = {k:json.loads((inpath/f"{k}.json").read_bytes()) for k in ("corpus","gold")}
                content[family]["hashes"]={f:sha(inpath/f) for f in ("corpus.json","gold.json","docs.f32","queries.f32")}
                content[family]["runs"]={}
                for mode in (["legacy","none","stable"] if family=="frozen" else ["none","stable"]):
                    path=TMP/("legacy" if mode=="legacy" else f"{family}-{mode}")
                    if mode=="stable" and (TMP/f"idle-{family}-stable").exists():
                        content[family]["runs"]["busy-stable"]=jsonl(path/"retrieval.jsonl")
                        path=TMP/f"idle-{family}-stable"
                    if mode=="stable" and (TMP/f"pinned-{family}-stable").exists():
                        content[family]["runs"]["pinned-stable"]=jsonl(TMP/f"pinned-{family}-stable/retrieval.jsonl")
                        content["affinity"]=json.loads((TMP/"affinity.json").read_bytes())
                    content[family]["runs"][mode]=jsonl(path/"retrieval.jsonl")
                    # Retain the first full timing arm preceding the optional
                    # presence-mask optimization. Every tree must still match.
                    if mode!="legacy" and (TMP/"before-freeze.json").exists():
                        path=TMP/f"before-{family}-{mode}"
                        content[family]["runs"]["before-"+mode]=jsonl(path/"retrieval.jsonl")
        if capture:
            content["legacy_meta"]=json.loads((TMP/"legacy.json").read_bytes())
            content["freeze"]=json.loads((TMP/"freeze.json").read_bytes())
            if (TMP/"before-freeze.json").exists():
                content["before_freeze"]=json.loads((TMP/"before-freeze.json").read_bytes())
            if (TMP/"pilot.json").exists():
                content["pilot_freeze"]=json.loads((TMP/"pilot.json").read_bytes())
                reference=content["frozen"]["runs"]["stable"]
                for name in ("pilot","pilot2","pilot3"):
                    pilot=jsonl(TMP/name/"retrieval.jsonl")
                    for r,s in zip(pilot,reference,strict=True):
                        for k in ("id","budget","hints","ids","endpoints"):
                            assert r[k]==s[k]
                        for k in ("pcst_blake3","evidence_digest","resolved_blake3"):
                            assert r["diagnostics"][k]==s["diagnostics"][k]
                    # These diagnostic runs preceded the first blind evaluation.
                    # Selected outputs are identical to the frozen stable arm.
                    content[name]=[dict(id=r["id"],hints=r["hints"],budget=r["budget"],
                        hits=r["hits"],fills=r["fills"],latency_ms=r["latency_ms"],
                        **{k:v for k,v in r["diagnostics"].items() if k.endswith("_ms")}) for r in pilot]
        else:
            content=json.loads(gzip.decompress((HERE/"cases.json.gz").read_bytes()))
        for freeze in ("before_freeze","pilot_freeze"):
            if freeze in content:
                for k in ("product","hints","adapted","blind_seed","generator","v031_source"):
                    assert content[freeze][k]==content["freeze"][k]
        summary={"qwen_crosscheck":counts, "runs":{}, "failures":[]}
        for family,seed in (("frozen",42),("blind",BLIND)):
            corpus=content[family]["corpus"]
            assert corpus["seed"]==seed
            base = stage/"repro/dataset" if family=="frozen" else TMP/"blind"
            ppr_receipt(content[family],base if capture else None)
            gold=content[family]["gold"]
            defaults={(r["id"],r["budget"]): r for r in jsonl(stage/"repro/native/retrieval.jsonl")} if family=="frozen" else {}
            for mode in content[family]["runs"]:
                for hints in ([False] if mode=="legacy" else [False,True]):
                    group = f"{family}-{mode}-"+("guided" if hints else "default")
                    rows={(r["id"],r["budget"]):r for r in content[family]["runs"][mode] if r.get("hints",False)==hints}
                    if mode=="stable" or mode.startswith(("before-", "busy-", "pinned-")):
                        base_mode="none" if mode=="stable" else mode.split("-",1)[1]
                        reference={(r["id"],r["budget"]):r for r in content[family]["runs"][base_mode] if r["hints"]==hints}
                    else:
                        reference=defaults if not hints else None
                    results=check_arm(corpus,gold,rows,tok,mode.endswith("none"),reference,bool(reference))
                    summary["runs"][group]=results
                    print(group, [r["complete80"] for r in results.values()], results["512"]["all_latency"],results["512"]["both_cached"])
                    if not hints:
                        expected=[30,30,30] if family=="frozen" else None
                        if expected:
                            assert [r["complete80"] for r in results.values()]==expected
                    if hints:
                        for budget,r in results.items():
                            if r["utf8_control80"]<60:
                                summary["failures"].append([group,budget,"strict_byte_control"])
                            if r["complete80"]<60 or any(r["hop"][k]["packed"]<n for k,n in [(2,29),(3,20),(4,10)]):
                                summary["failures"].append([group,budget,"complete"])
                    if mode=="stable":
                        if any(not r["both_cached"]["n"] for r in results.values()):
                            summary["failures"].append([group,"cache"])
                        elif results["512"]["both_cached"]["p50_ms"]>=10:
                            summary["failures"].append([group,"warm_p50_ms"])
        if capture:
            payload=json.dumps(content,ensure_ascii=False,separators=(",",":"),allow_nan=False).encode()
            (HERE/"cases.json.gz").write_bytes(gzip.compress(payload, compresslevel=8,mtime=0))
        summary["cases_sha256"]=sha(HERE/"cases.json.gz")
        if capture:
            dump(HERE/"results.json", summary)
        else:
            assert json.loads(json.dumps(summary))==json.loads((HERE/"results.json").read_bytes())
        if summary["failures"]:
            raise SystemExit(summary["failures"])
    finally:
        tokenizer.close()


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive",type=Path,default=Path("../Archive"))
    parser.add_argument("--record",action="store_true")
    args=parser.parse_args()
    if not __debug__:
        raise SystemExit("Enable assertions")
    evaluate(args.archive.resolve(), args.record)
