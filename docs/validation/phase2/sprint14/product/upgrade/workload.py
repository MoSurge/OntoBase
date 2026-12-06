"""Runs outside the candidate source tree with the installed old or candidate wheel."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
from tempfile import TemporaryDirectory
from ontobase import OntoBase, OntoBaseError


def command(*args):
    p = subprocess.run(args, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if p.returncode:
        raise RuntimeError(f"{list(map(str, args))}\nexit={p.returncode}\n{p.stdout}\n{p.stderr}")
    return json.loads(p.stdout)


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def operation_error(fun):
    try:
        fun()
    except OntoBaseError as e:
        return e.code
    raise AssertionError("expected a structured rejection")


def seed(a, ph, sc):
    data, action = a.root / "data", a.root / "action"
    a.root.mkdir()
    catalog = ph["catalog"]()
    for p, name in [(34, "equality"), (35, "oneObject")]:
        catalog["tbox"]["predicates"][str(p)] = {"name": name, "datatype": "node"}
    catalog["rbox"]["same_as"] = 34
    catalog["rbox"]["functional"] = sorted(set(catalog["rbox"].get("functional", [])) | {35})
    passage, sensor, hub = [ph[k] for k in ("PASSAGE", "SENSOR", "HUB")]
    fact = ph["fact"]
    with OntoBase.open(data, tenant=7) as db:
        e = db.define_schema(catalog)
        text = "Public sensor maintenance notes."
        first = db.write([
            fact(1, passage, 1, {"node": ph["PASSAGE_CLASS"]}),
            fact(2, passage, 4, {"text": text}, external=True,
                 field={"kind": "text", "model_id": 1, "body": text}),
            fact(3, passage, 31, {"node": sensor}),
            fact(4, passage, 32, {"i64": "1"},
                 field={"kind": "dense", "model_id": 8, "values": [0.0, 1.0], "bit_width": 4}),
            fact(5, sensor, 31, {"node": hub}),
            fact(7, ph["ident"](2, 55), 4, {"text": "PRIVATE-S14-LAKE-CANARY"}, policy_tags=["private"]),
        ], expected_head=e)
        assert db.wait_entailed(first) == first
    extra = command(a.host, "seed", data)
    compact = command(a.host, "compact", data)
    with OntoBase.open(data, tenant=7) as db:
        db.wait_entailed(compact)
        e, recall, _ = ph["consolidate"](db, compact)
        db.snapshot(commit=e, valid_at=0).bind_stream(a.root / "raw", ph["CONFIG"])
        transitions=[]
        for seq, v in enumerate([9]*6 + [0]*6 + [9]*6):
            event={"op":"telemetry_submit","partition":"meter","seq":str(seq),"at_ns":str(seq+10),"value":str(v)}
            out=db.snapshot(commit=e,valid_at=0).memory(event)
            assert out["processed"] == str(seq)
            if out["outcome"].get("receipt"):
                transitions.append(out["outcome"]["kind"])
                e=int(out["outcome"]["receipt"]["commit"])
        assert transitions==["enter","recover","enter"]
        assert db.wait_entailed(e)==e
        snap=db.snapshot(commit=e)
        lake=snap.export_lake()
        assert snap.inspect_lake()==lake
        bundle=snap.export_bundle(a.root/"archive")
    # A second tenant genuinely exists in the same v0.2 DB, with an empty independent main.
    with OntoBase.open(data,tenant=8) as other:
        assert other.snapshot().commit==0
    wasm=a.frozen/"crates/ontobase-cli-sdk/tests/fixtures/receipt.wasm"
    action0, original=sc["prepare"](action,wasm)
    action1=sc["acknowledge"](action,action0,original)
    with OntoBase.open(action,tenant=7) as db:
        action_archive=db.snapshot(commit=action1).export_bundle(a.root/"action-archive")
    return dict(first=first,**extra,compact=compact,head=e,recall=recall,event=event,
                transitions=transitions,lake=lake,bundle=bundle,action0=action0,action1=action1,
                action_bundle=action_archive)


def observations(a, meta, ph, sc, restored=False):
    data, action=a.root/"data",a.root/"action"
    out={}
    query="MATCH (a)-[:related]->(b) RETURN a AS source, b AS target"
    pgq="SELECT source, target FROM GRAPH_TABLE(g MATCH (a)-[:related]->(b) COLUMNS(a AS source, b AS target))"
    epochs=(meta["first"],meta["root_epoch"],meta["compact"])
    checks=[]
    for principal in ("operator","reader"):
        with OntoBase.open(data,tenant=7,principal=principal) as db:
            for e in epochs:
                for at in (None,0,9):
                    v=db.snapshot(commit=e,valid_at=at)
                    gql=v.query("gql",query)
                    assert gql==v.query("pgq",pgq)
                    checks.append([principal,e,at,gql])
    if not restored:
        with OntoBase.open(data,tenant=7,branch="audit-fork") as fork:
            forks=fork.snapshot(commit=meta["fork_epoch"],valid_at=1).query("gql",query)["rows"]
            assert [ph["ident"](2,90),ph["ident"](2,91)] in [r["values"] for r in forks]
            out["U1_branch"] = forks
        with OntoBase.open(data,tenant=8) as other:
            assert other.snapshot().commit==0
            out["U1_tenant_B_head"]=0
    out["U1_public_temporal"] = checks
    out["U1_cli"]=command(a.cli,"--db",data,"--tenant","7","query","--dialect","gql","--commit",str(meta["compact"]),query)
    out["U2"]=command(a.host,"observe",data,str(meta["root_epoch"]))
    out["U2_sealed"]=command(a.host,"observe",data,str(meta["compact"]))
    for group in (out["U2"],out["U2_sealed"]):
        assert group[0]["score"]==[[1],1] and group[1]["score"]==[[1],0],group
        assert group[0]["aliases"] and "FunctionalProperty" in group[0]["conflicts"]
        assert group[2]["score"] is None and group[2]["conflicts"]=="[]"
    out["U3"]={}
    before=command(a.host,"managed-slots",data,str(meta["compact"]))
    after=command(a.host,"managed-slots",data,str(meta["head"]))
    assert before==[] and len(after)==2 and len({r["id"] for r in after})==2
    closed,opened=sorted(after,key=lambda r:r["start"])
    assert closed["start"]<closed["end"]<opened["start"] and opened["end"] is None
    out["U3"]["managed"]=[before,after]
    for principal in ("operator","reader"):
        with OntoBase.open(data,tenant=7,principal=principal) as db:
            cur=db.snapshot(commit=meta["head"],valid_at=0)
            old=db.snapshot(commit=meta["compact"],valid_at=0)
            memory=cur.memory(meta["recall"])
            if principal=="operator": assert {r["tier"]["type"] for r in memory}=={"semantic","procedural","episodic"},(principal,memory)
            out["U3"][principal]=[old.memory(meta["recall"]),memory]
            if principal=="operator":
                with TemporaryDirectory() as spool:
                    cur.bind_stream(spool,ph["CONFIG"])
                    status=cur.memory({"op":"telemetry_receipt","partition":"meter"})
                    assert status["processed"]=="17"
                    assert cur.memory(meta["event"])["outcome"]["kind"]=="duplicate"
                    assert db.snapshot().commit==meta["head"]
                out["U3"]["cursor"]=status
            out["U1_slots_"+principal]=ph["slot_hits"](cur)
            with cur.decision() as decision:
                hits=decision.ground({"text":"maintenance"},top_k=3)["hits"]
                assert hits
                out["U1_text_"+principal]=hits
    out["U4"]={}
    with OntoBase.open(data,tenant=7) as db, TemporaryDirectory() as tmp:
        snap=db.snapshot(commit=meta["head"])
        pub=snap.inspect_lake()
        assert pub==meta["lake"]
        files=Path(tmp)/"lake"
        snap.lake_files(files)
        table=ph["check_files"](files,pub)
        inventory={}
        for file in sorted(files.rglob("*")):
            if file.is_file():
                assert b"PRIVATE-S14-LAKE-CANARY" not in file.read_bytes()
        portable=data/"lake"/pub["root"]/"files"
        for file in sorted(portable.rglob("*")):
            if file.is_file():
                inventory[file.relative_to(portable).as_posix()]=digest(file)
        assert any(f.startswith("warm/") for f in inventory)
        assert len(table)==3
        values={name:command(a.host,"lake-values", files/name/"data"/(str(table[name]["snapshot"])+".parquet"))
                for name in ("facts_stated","facts_inferred")}
        assert any(r["end"]==9 for r in values["facts_stated"])
        assert "Public sensor maintenance notes." in json.dumps(values)
        assert "PRIVATE-S14-LAKE-CANARY" not in json.dumps(values)
        out["U4"]={"tables":table,"files":inventory,"publication":pub,"decoded_variants":values}
    with OntoBase.open(data,tenant=7,principal="reader") as db:
        try:
            low=db.snapshot(commit=meta["head"]).inspect_lake()
        except OntoBaseError as err:
            low={"rejected":err.code}
        out["U4"]["low"]=low
    out["U5"]={}
    with OntoBase.open(action,tenant=7) as db:
        assert db.snapshot().commit==meta["action1"]
        cycle=[]
        for at in (0,4,5,10):
            view=db.snapshot(commit=meta["action0"],valid_at=at)
            proof=view.explain(sc["A"],sc["LINK"],{"node":sc["A"]},top_k=1)
            assert bool(proof)==(at<5)
            cycle.append([at,proof,view.query("gql",sc["GQL"])])
        out["U2_cycle"]=cycle
        # Full bundles carry the module digest and catalog, while module installation
        # is a trusted host action. A receipt lookup does not substitute unsigned guest code.
        if restored:
            db.install_module((a.frozen/"crates/ontobase-cli-sdk/tests/fixtures/receipt.wasm").read_bytes())
        snap=db.snapshot(commit=meta["action0"],valid_at=sc["AT"])
        with snap.decision(host_event=db.independent_host_event()) as decision:
            saved=decision.invoke("review",sc["A"],{},"independent-review")
            assert saved["status"]=="completed"
            out["U5"]["replay"]=saved
            err=operation_error(lambda:decision.invoke("review",sc["B"],{},"independent-review"))
            out["U5"]["different_args"]=err
        assert db.snapshot().commit==meta["action1"]
    with sc["Mcp"](a.cli,action) as m:
        ground=m.tool("onto_ground_entities",scope={"branch":"main","commit":str(meta["action1"]),"valid_at_ns":"10"},
                        query={"text":"Archived"},top_k=3)
        gate=m.tool("onto_invoke_action",context_id=ground["context_id"],action="review",focus=sc["A"],args={},
                    idempotency_key="pending-s14",approval_ticket=True)
        assert gate["status"]=="hitl_approval_required" and gate["ticket"]["id"],gate
        try:
            m.call("ontobase/approve",{"ticket":gate["ticket"]["id"]})
        except RuntimeError as err:
            assert "error" in str(err)
        else:
            raise AssertionError("public client resumed the ticket")
        out["U5"].update({"untrusted_approval":gate["status"],"public_resume":"rejected"})
    out["U5"]["restarted_authority"]=command(a.host,"resume",action,str(meta["action1"]),gate["ticket"]["id"])
    with OntoBase.open(action,tenant=7) as db:
        assert db.snapshot().commit==meta["action1"]
    return out


def restore(a,meta):
    bad={}
    for source,target,key in [("archive","data","bundle"),("action-archive","action","action_bundle")]:
        folder=a.root/source
        with OntoBase.open(a.root/target,tenant=7) as db:
            v=db.snapshot(commit=0)
            assert v.import_bundle(folder,key="restore")["root"]==meta[key]["root"]
            assert v.import_bundle(folder,key="restore")["root"]==meta[key]["root"]
            old_head=db.snapshot().commit
            stale=operation_error(lambda:v.import_bundle(folder,key="stale-cas"))
            assert stale=="Fenced" and db.snapshot().commit==old_head,stale
            bad[target+"_stale_cas"]=stale
    for fault in ("missing","damaged"):
        with TemporaryDirectory() as tmp:
            work=Path(tmp)
            damaged=work/"archive"
            shutil.copytree(a.root/"archive",damaged)
            # Preserve the manifest and change one referenced content object.
            f=next(f for f in sorted(damaged.rglob("*")) if f.is_file() and f.name not in {"manifest.json","bundle.json"} and f.stat().st_size)
            if fault=="missing": f.unlink()
            else:
                raw=bytearray(f.read_bytes());raw[len(raw)//2]^=1;f.write_bytes(raw)
            with OntoBase.open(work/"empty",tenant=7) as db:
                bad[fault]=operation_error(lambda:db.snapshot().import_bundle(damaged,key="bad"))
                assert db.snapshot().commit==0
    return bad


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument("mode",choices=["seed","read","restored"])
    for field in ("root","metadata","out","cli","host","frozen"):
        parser.add_argument("--"+field,type=Path,required=True)
    a=parser.parse_args()
    ph=runpy.run_path(str(a.frozen/"quickstart/phase1.py"))
    sc=runpy.run_path(str(a.frozen/"quickstart/scenario.py"))
    if a.mode=="seed":
        result=seed(a,ph,sc)
    else:
        meta=json.loads(a.metadata.read_text())
        bad=restore(a,meta) if a.mode=="restored" else {}
        result=observations(a,meta,ph,sc,a.mode=="restored")
        result["U6_bad"]=bad
        epoch=command(a.host,"withdraw",a.root/"data")
        updated=command(a.host,"observe",a.root/"data",str(epoch))
        assert updated[0]["score"]==updated[1]["score"]==[[1],1]
        original=command(a.host,"observe",a.root/"data",str(meta["root_epoch"]))
        for past,reread in zip(result["U2"],original,strict=True):
            # wait_entailed returns the current durable watermark, including
            # later epochs. Query rows and proof scores are fixed at the pin.
            assert reread["watermark"]>=past["watermark"]>=meta["root_epoch"]
            assert {k:v for k,v in past.items() if k!="watermark"}=={k:v for k,v in reread.items() if k!="watermark"},[k for k in past if k!="watermark" and past[k]!=reread[k]]
        result["U2_strong_root_withdrawn"]={"new":updated,"historical_unchanged":True}
    a.out.write_text(json.dumps(result,sort_keys=True,indent=2)+"\n",encoding="utf8")

if __name__=="__main__":
    if not __debug__:raise RuntimeError("assertions must be enabled")
    main()
