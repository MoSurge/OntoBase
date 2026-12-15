"""Read-only, stdlib S2 replay, including a specialization of v0.3.1 grow().

Frozen stage-2 is the only data input. No detector, model or rule changes.
Run with python -B replay.py <stage-2-directory> --verify.
"""
import argparse
from collections import Counter, defaultdict
import hashlib
import json
import math
from pathlib import Path
import statistics
import struct

BUDGETS = (256, 512, 1024)
QIDS = [f"Q{i:03}" for i in range(41, 121)]
SCALE = 10**12
ARCHIVE_MANIFEST = "fbb07309f3a0d99428189c69425c4b1e2ea20626e2e4d55901b86299616300d3"
HERE = Path(__file__).resolve().parent


def read_archive(root):
    """Check all inputs and GPU outputs used here, before decoding them."""
    payload = (root / "checksums.json").read_bytes()
    assert hashlib.sha256(payload).hexdigest() == ARCHIVE_MANIFEST
    manifest = json.loads(payload)

    def get(path):
        data = (root / path).read_bytes()
        assert hashlib.sha256(data).hexdigest() == manifest[path]["sha256"], path
        return data

    for file in ("native/src/main.rs", "dataset/corpus.py", "scripts/packing.py",
                 "scripts/gpu.py", "native/index.json"):
        get("repro/" + file)

    corpus = json.loads(get("repro/dataset/corpus.json"))
    assert corpus["seed"] == 42
    questions = {q["id"]: (i, q) for i, q in enumerate(corpus["questions"]) if q["slice"] == 2}
    assert sorted(questions) == QIDS
    docs = {d["id"]: d for d in corpus["docs"]}
    assert list(docs) == [f"D{i:04d}" for i in range(1, 1253)]
    refs = json.loads(get("repro/dataset/gold.json"))
    native = {}
    for line in get("repro/native/retrieval.jsonl").splitlines():
        x = json.loads(line)
        if x["id"] in questions:
            key = x["id"], x["budget"]
            assert key not in native
            native[key] = x
    assert len(native) == 240
    raw = defaultdict(dict)
    shards = 0
    for file in manifest:
        if not file.startswith("raw/ontobench-") or not file.endswith(".jsonl"):
            continue
        shards += 1
        for line in get(file).splitlines():
            row = json.loads(line)
            if (row["system"] != "ontobase" or row["qid"] not in questions
                    or row["protocol"] != "chat_gbnf"):
                continue
            key = row["qid"], row["budget"]
            assert row["model"] not in raw[key]
            assert row["seed"] == 42 and row["evidence_ids"] == refs[row["qid"]]["support"]
            ids = row["retrieved_ids"]
            assert ids == native[key]["ids"][:len(ids)]
            expected = "\n".join(f"[{i}] {docs[i]['text']}" for i in ids)
            assert expected == row["context"] and row["context_tokens"] <= key[1]
            assert row["next_context_tokens"] is None or row["next_context_tokens"] > key[1]
            raw[key][row["model"]] = len(ids)
    assert shards == 18 and raw.keys() == native.keys()
    for (_, b), models in raw.items():
        assert set(models) == ({"q7", "q32"} if b != 512 else {"q15", "q7", "q14", "m24", "q32"})

    def vectors(file):
        return list(struct.iter_unpack("<768f", get(f"repro/dataset/{file}.f32")))

    return questions, docs, refs, native, raw, vectors("docs"), vectors("queries")


def record_bytes(**obj):
    return len(json.dumps(obj, separators=(",", ":")).encode("ascii")) + 1


def costs():
    """For this corpus every entity and fact is 18 decimal digits, predicates are two digits.
    pcst_wire(false) strips proof but adds trust_tier and uses hex-quoted strings.
    Cost-only ablation is artificial (no proof charge), never an export format.
    """
    entity = (2 << 56) + (42 << 40) + 1
    fact = (3 << 56) + (42 << 40) + 1000000
    tokenizer = "ontobase-utf8-byte-v1"
    header = record_bytes(root=entity, at=225, tokenizer=tokenizer)
    node = record_bytes(node=entity, passages=[], seed_evidence=[])
    edge = [entity, 10, entity + 1]
    stated = record_bytes(edge=edge, proof={"stated": fact, "trust": 2})
    wire_header = record_bytes(root=f"{entity:016x}", at="225", tokenizer=tokenizer)
    wire = record_bytes(edge=[f"{entity:016x}", "0000000a", f"{entity+1:016x}"],
                        trust_tier="external_untrusted")
    return {"native": (header + node, node + stated),
            "wire_no_proof": (wire_header + node, node + wire),
            "zero_proof_cost": (header + node, node + record_bytes(edge=edge))}


class Graph:
    def __init__(self, docs):
        # All S2 queries share epoch 3 and day 225, public. At the last epoch
        # the archive bounds are exactly the historical close/open intervals.
        self.live = {i:d for i,d in docs.items() if d["acl"] == "public" and d["epoch"] <= 3
                     and d["start"] <= 225 and (d["end"] is None or d["end"] > 225)}
        self.names = sorted({d[k] for d in self.live.values() for k in ("s","o")})
        self.n = len(self.names)
        self.ix = {v:i for i,v in enumerate(self.names)}
        self.adj = [[] for _ in self.names]
        self.ends = {}
        self.by_pair = {}
        for eid,d in sorted(self.live.items(), key=lambda x: (x[1]["s"], x[1]["p"], x[1]["o"])):
            a,b = self.ix[d["s"]],self.ix[d["o"]]
            assert a != b and (a,b) not in self.by_pair
            self.ends[eid] = a,b
            self.by_pair[a,b] = self.by_pair[b,a] = eid
            self.adj[a].append(b)
            self.adj[b].append(a)
        assert (self.n,len(self.live)) == (956,1092)
        assert len({d["p"] for d in docs.values()}) == 17
        reached = {0}
        for _ in range(self.n):
            expanded = reached.union(peer for i in reached for peer in self.adj[i])
            if len(expanded)==len(reached):
                break
            reached = expanded
        assert len(reached) == self.n

    def ppr(self, anchor, cos, seeds, damping):
        # Explicit left-to-right accumulation, like Iterator::sum on f64.
        restart = [0.] * self.n
        restart[anchor] = 1.
        for e in seeds:
            for u in self.ends[e]:
                restart[u] += cos[e]*cos[e]
        total = 0.
        for w in restart:
            total += w
        restart = [w/total for w in restart]
        mass = restart
        for step in range(1,129):
            out = [(1.-damping)*w for w in restart]
            for i,row in enumerate(self.adj):
                tr = damping * mass[i] / len(row)
                for j in row:
                    out[j] += tr
            err = 0.
            for old,new in zip(mass,out):
                err += abs(new-old)
            mass = out
            if err*damping <= 1e-9*(1.-damping):
                assert abs(math.fsum(mass)-1.) < 1e-12
                return mass,step
        raise ValueError("PPR iteration cap")

    def grow(self, root, mass, capacities, *, root_first=False):
        """Equal per-arc byte charges here only. BFS sorted by (distance, ID)
        exactly reproduces Reverse<(cost,index)> and strict cost updates.
        Compute the best gain at each distance once per distinct tree state.
        Smaller capacities just omit longer paths. No look-ahead past the cap.
        """
        prizes = [math.floor(v*SCALE+.5) for v in mass]
        scans = {}

        def layers(chosen):
            if chosen in scans:
                return scans[chosen]
            prev = [-1]*self.n
            gain = [0]*self.n
            for i in chosen:
                prev[i] = i
            group = sorted(chosen)
            if root_first:
                group.remove(root)
                group.insert(0, root)
            options = []
            while group:
                pending = []
                best = -1
                for i in group:
                    for j in self.adj[i]:
                        if prev[j] == -1:
                            prev[j] = i
                            gain[j] = gain[i]+prizes[j]
                            pending.append(j)
                            if best == -1 or gain[j]>gain[best] or (gain[j]==gain[best] and j<best):
                                best = j
                if best >= 0:
                    options.append((best,gain[best]))
                group = sorted(pending)
            scans[chosen] = options,prev
            return options,prev

        def solve(cap):
            selected = frozenset([root])
            edges = []
            prize = prizes[root]
            best = (prize,0,[])
            while len(edges)<cap:
                options,prev = layers(selected)
                top = None
                win = None
                for d,(i,gain) in enumerate(options[:cap-len(edges)],1):
                    if gain <= 0:
                        continue
                    if top is None or gain>top[0]:
                        top = gain,d,i
                    if (win is None or gain*win[1]>win[0]*d
                            or (gain*win[1]==win[0]*d and i<win[2])):
                        win = gain,d,i
                if win is None:
                    break

                def attach(i):
                    path = []
                    while i not in selected:
                        path.append(self.by_pair[prev[i],i])
                        i = prev[i]
                    return path

                value = (prize+top[0], -len(edges)-top[1])
                if value>best[:2]:
                    best = (*value,edges+attach(top[2]))
                step = attach(win[2])
                assert len(step) == win[1]
                selected = selected.union(n for e in step for n in self.ends[e])
                edges.extend(step)
                prize += win[0]
            winner = (prize,-len(edges),edges) if (prize,-len(edges))>best[:2] else best
            return winner[0],winner[2]

        return {cap:solve(cap) for cap in sorted(set(capacities))}

    def prefix(self, root, cos, mass, edges):
        """Host's connected order after PCST, including its document tie break."""
        pool = set(edges)
        reached = {root}
        ordered = []
        while pool:
            options = []
            for i in pool:
                a,b = self.ends[i]
                if (a in reached) != (b in reached):
                    v = b if a in reached else a
                    score = mass[v]*(1.+cos[i])/math.sqrt(len(self.adj[v]))
                    options.append((-score,i,v))
            _,e,v = min(options)
            reached.add(v)
            ordered.append(e)
            pool.remove(e)
        return ordered


def dot(left,right):
    score = 0.
    for x,y in zip(left,right):
        score += x*y
    return max(0.,score)


def run(root):
    questions,docs,refs,native,raw,vectors,queries = read_archive(root)
    graph = Graph(docs)
    dvec = {d:v for d,v in zip(docs,vectors,strict=True) if d in graph.live}
    sizes = costs()
    caps = {name:{b:(180+8*b-base)//step for b in BUDGETS}
            for name,(base,step) in sizes.items()}
    assert sizes["native"] == (134,161)
    cases = {}
    for qid,(pos,q) in questions.items():
        assert (q["epoch"],q["t"],q["role"]) == (3,225,"public")
        anchor = graph.ix[q["anchor"]]
        cos = {i:dot(queries[pos],v) for i,v in dvec.items()}
        seeds = sorted((k for k in cos if cos[k]>0.),key=lambda k:(-cos[k],k))[:8]
        ms,it = graph.ppr(anchor,cos,seeds,.75)
        low,_ = graph.ppr(anchor,cos,seeds,.5)
        selected = graph.grow(anchor,ms,[n for c in caps.values() for n in c.values()])
        defaults = graph.grow(anchor,low,caps["native"].values())
        tie = graph.grow(anchor,ms,caps["native"].values(),root_first=True)
        ranking = sorted(range(graph.n),key=lambda v:(-ms[v],v))
        ranks = {v:k+1 for k,v in enumerate(ranking)}
        support = refs[qid]["support"]
        assert len(support) == q["hops"]
        chain = [anchor]
        for e in support:
            s,o = graph.ends[e]
            assert chain[-1] == s
            chain.append(o)
        terminal = chain[-1]
        assert graph.names[terminal] == refs[qid]["answer"] and len(graph.adj[terminal])==1

        def hub(u):
            hubs = {graph.ix[d["o"]]:e for e,d in graph.live.items()
                    if d["p"]=="shares_news" and graph.ix[d["s"]]==u}
            assert len(hubs)==1
            return hubs

        src_hub, dst_hub = hub(anchor),hub(chain[1])
        via = [e for j in src_hub.keys() & dst_hub.keys() for e in (src_hub[j],dst_hub[j])]
        sibling = next(graph.ix[d["o"]] for d in graph.live.values()
                       if graph.ix[d["s"]]==chain[-2] and d["p"]=="invoice_ref")
        receipt = dict(hops=q["hops"], support=support, dense_top8=seeds,
                       invoice_leaf_same_mass=ms[terminal]==ms[sibling],
                       common_hub_edges=via,
                       node_path=[graph.names[v] for v in chain],
                       ppr_ranks=[ranks[v] for v in chain],
                       ppr_prizes=[math.floor(ms[v]*SCALE+.5) for v in chain],
                       terminal_mass=ms[terminal],terminal_rank=ranks[terminal],
                       terminal_rank_default=1+sum((low[v],-v)>(low[terminal],-terminal) for v in range(graph.n)),
                       terminal_rank_tied=sum(low_val==ms[terminal] for low_val in ms),
                       terminal_strictly_better=sum(low_val>ms[terminal] for low_val in ms),
                       ppr_iterations=it,by_budget={})
        for b in BUDGETS:
            baseline = native[qid,b]
            diag = baseline["diagnostics"]
            assert diag["solver"] == "Feasible" and diag["root"] == q["anchor"]
            assert diag["graph_edges"] == diag["visible_edges"] == len(graph.live)
            assert diag["graph_nodes"] == graph.n and diag["commit"]==182
            assert seeds == diag["cosine_seeds"]
            assert diag["byte_budget"] == 180+8*b
            cap = caps["native"][b]
            prize,tree = selected[cap]
            assert prize==diag["pcst_prize"],(qid,b,prize,diag["pcst_prize"])
            assert len(tree)==cap and 134+len(tree)*161==diag["pcst_bytes"]
            ordered = graph.prefix(anchor,cos,ms,tree)
            assert ordered==baseline["ids"],(qid,b,ordered,baseline["ids"])
            assert all([docs[i]["s"],docs[i]["p"],docs[i]["o"]]==y
                       for i,y in zip(ordered,baseline["endpoints"],strict=True))
            seen = {v for e in tree for v in graph.ends[e]}
            missing = [e for e in support if e not in tree]
            prefixes = raw[qid,b]
            saved = {k:set(support)<=set(ordered[:v]) for k,v in prefixes.items()}
            assert all(v < len(ordered) and not (set(ordered[v:]) & set(support))
                       for v in prefixes.values())
            assert (ranks[terminal] > cap+1) == (support[-1] in missing)
            assert bool(via) == (support[0] in missing)
            assert set(via) <= set(ordered)
            alt_prize,alt = tie[cap]
            assert prize == alt_prize
            assert seen == {v for e in alt for v in graph.ends[e]}
            assert support[0] in alt
            receipt["by_budget"][str(b)] = dict(
                terminal_outside_capacity=ranks[terminal]>cap+1,
                terminal_strictly_outside=receipt["terminal_strictly_better"]>=cap+1,
                root_first_complete=set(support)<=set(alt),
                complete=not missing,missing=missing,
                missing_positions=[k+1 for k,e in enumerate(support) if e not in tree],
                answer_parent_in_tree=chain[-2] in seen,
                strictly_worse_nodes_selected=sum(ms[v]<ms[terminal] for v in seen),
                prize=prize,tree_order=ordered,
                prefix_length=prefixes,packed=saved,
                default_damping_complete=set(support)<=set(defaults[cap][1]),
                wire_no_proof_complete=set(support)<=set(selected[caps["wire_no_proof"][b]][1]),
                zero_proof_cost_complete=set(support)<=set(selected[caps["zero_proof_cost"][b]][1]))
        cases[qid]=receipt
    totals = summarize(cases)
    return dict(checksums_sha256=ARCHIVE_MANIFEST,charges=sizes,capacities=caps,totals=totals,cases=cases)


def summarize(cases):
    groups = {}
    for h in (2,3,4,None):
        group = {k:c for k,c in cases.items() if h is None or c["hops"]==h}
        ranks = [x["terminal_rank"] for x in group.values()]
        item = dict(n=len(group),terminal_rank_min=min(ranks),
                    terminal_rank_median=statistics.median(ranks),terminal_rank_max=max(ranks),
                    terminal_in_top8=[k for k,c in group.items() if c["support"][-1] in c["dense_top8"]],
                    first_in_top8=sum(c["support"][0] in c["dense_top8"] for c in group.values()),
                    invoice_tie=sum(c["invoice_leaf_same_mass"] for c in group.values()),
                    via_hub=[k for k,c in group.items() if c["common_hub_edges"]],
                    budgets={})
        for b in BUDGETS:
            recs = {k:c["by_budget"][str(b)] for k,c in group.items()}

            def total(key):
                return sum(r[key] for r in recs.values())

            packed = Counter()
            lost = 0
            missing = Counter()
            for k,r in recs.items():
                if r["missing_positions"]:
                    missing[",".join(map(str,r["missing_positions"]))]+=1
                for m,ok in r["packed"].items():
                    assert ok == r["complete"], (k,b,m)
                    packed[m] += ok
                    lost += int(r["complete"] and not ok)
            item["budgets"][str(b)]=dict(
                packed_observations=sum(len(r["prefix_length"]) for r in recs.values()),
                trimmed_observations=sum(length < len(r["tree_order"]) for r in recs.values()
                                         for length in r["prefix_length"].values()),
                trimmed_gold_edges=0,
                graph_missing=0,terminal_outside_capacity=total("terminal_outside_capacity"),
                terminal_strictly_outside=total("terminal_strictly_outside"),
                terminal_absent=sum(group[k]["support"][-1] in r["missing"] for k,r in recs.items()),
                absent_with_parent=sum(group[k]["support"][-1] in r["missing"] and
                                       r["answer_parent_in_tree"] for k,r in recs.items()),
                missing_positions=dict(sorted(missing.items())),
                pcst_complete=total("complete"),pcst_to_tokenizer_new_failures=lost,
                packed_complete=dict(sorted(packed.items())),
                root_first_complete=total("root_first_complete"),
                default_damping_complete=total("default_damping_complete"),
                wire_no_proof_complete=total("wire_no_proof_complete"),
                zero_proof_cost_complete=total("zero_proof_cost_complete"))
        groups[str(h) if h else "all"]=item
    return groups


if __name__ == "__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive",type=Path)
    group=parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--verify",action="store_true")
    group.add_argument("--record",action="store_true")
    args=parser.parse_args()
    if not __debug__:
        raise RuntimeError("Use Python without -O to keep invariants enabled.")
    result=run(args.archive)
    target=HERE/"multihop.json"
    assert not target.resolve().is_relative_to(args.archive.resolve())
    assert not target.is_symlink()
    # Retain human-readable totals and one independently addressable line per ID.
    cases = result.pop("cases")
    body = ",\n".join(f'    "{qid}": '+json.dumps(case,sort_keys=True,separators=(",",":"))
                       for qid,case in sorted(cases.items()))
    text = json.dumps(result,sort_keys=True,indent=2)[:-2] + ',\n  "cases": {\n' + body + '\n  }\n}'
    if args.verify:
        assert text==target.read_text(encoding="utf8").strip()
    else:
        with target.open("x",encoding="utf8",newline="\n") as out:
            out.write(text+"\n")
    print("PASS: 240 native trees (prize + bytes + ordered IDs), 720 model prefixes")
    print(json.dumps(result["totals"]["all"],indent=2))
