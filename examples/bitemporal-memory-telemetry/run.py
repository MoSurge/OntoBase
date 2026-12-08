"""Replay maintenance notes and noisy sensor samples; recover a portable archive."""
import argparse
import base64
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

from ontobase import OntoBase, OntoBaseError

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from _shared import display, ensure_assertions, phase1 as model

DAY = 86_400_000_000_000
def states(db, epoch, at, alert):
    return db.snapshot(commit=epoch,valid_at=at).memory({"op":"memory_recall","fact_ids":[alert]})


def observe(work):
    bundle, target = work/"bundle", work/"restored"
    with TemporaryDirectory(dir=work) as disposable:
        path = Path(disposable)/"source"
        with OntoBase.open(path,tenant=7) as db:
            schema = model.catalog()
            schema["immortal"] = [9]
            schema["tbox"]["predicates"]["30"]["datatype"] = "node"
            epoch = db.define_schema(schema)
            epoch = db.write([model.fact(i, node, 1, {"node":model.PASSAGE_CLASS})
                              for i,node in enumerate((model.SENSOR,model.HUB),1)],expected_head=epoch)
            epoch, recall, first_ranking = model.consolidate(db,epoch)
            later = db.snapshot(commit=epoch,valid_at=DAY).memory(recall)
            early_weights = {r["tier"]["type"]:r["weight"] for r in first_ranking}
            late_weights = {r["tier"]["type"]:r["weight"] for r in later}
            for tier in ("episodic","semantic"):
                assert 0 < late_weights[tier] == early_weights[tier]/2
            assert late_weights["procedural"] == early_weights["procedural"]
            config = {**model.CONFIG, "on_hex": model.HUB}
            db.snapshot(commit=epoch,valid_at=0).bind_stream(work/"raw",config)
            # Sway between the two thresholds before/after an actual incident.
            values = [4,6]*24 + [9]*6 + [4,6]*24 + [0]*6 + [4,6]*23 + [9,9]
            before = epoch
            transitions = []
            alert = None
            for seq, value in enumerate(values):
                at = 10+seq
                event = {"op":"telemetry_submit","partition":"meter","seq":str(seq),
                         "at_ns":str(at),"value":str(value)}
                response = db.snapshot(commit=epoch,valid_at=at).memory(event)
                assert response["processed"] == str(seq)
                outcome = response["outcome"]
                if "receipt" in outcome:
                    epoch = int(outcome["receipt"]["commit"])
                    transitions.append((outcome["kind"],at,epoch))
                    if outcome["kind"] == "enter":
                        alert = base64.urlsafe_b64decode(outcome["receipt"]["output"]+"===").hex()
            assert [kind for kind,_,_ in transitions] == ["enter","recover"]
            (_,start,opened),(_,end,closed) = transitions
            gap_view = db.snapshot(commit=closed, valid_at=at + 60)
            request = {"op":"telemetry_receipt","partition":"meter"}
            cursor = gap_view.memory(request)
            try:
                gap_view.memory({**event, "seq":str(seq+1), "at_ns":str(at+60)})
            except OntoBaseError as error:
                assert "event-time gap requires explicit restart" in str(error)
            else:
                raise AssertionError("silent interval contributed to high dwell")
            assert gap_view.memory(request) == cursor and db.snapshot().commit == closed
            assert db.wait_entailed(closed) == closed
            audit = [(before,start),(opened,end),(closed,start-1),(closed,start),(closed,end-1),(closed,end)]
            source = [states(db,e,t,alert) for e,t in audit]
            assert [bool(r) for r in source] == [False,True,False,True,True,False],source
            tip = db.snapshot(commit=closed)
            published = tip.export_lake()
            files = tip.lake_files(work/"iceberg")
            assert files["root"] == published["root"]
            alignment = json.loads((work/"iceberg/alignment.json").read_text())
            assert {t["name"] for t in alignment["tables"]} == {"objects_shredded","facts_stated","facts_inferred"}
            receipt = tip.export_bundle(bundle)
    assert not path.exists()
    with OntoBase.open(target,tenant=7) as db:
        assert db.snapshot().commit == 0
        assert db.snapshot().import_bundle(bundle,key="incident-restore")["root"] == receipt["root"]
    with OntoBase.open(target,tenant=7) as db:
        assert [states(db,e,t,alert) for e,t in audit] == source
        assert db.snapshot(commit=closed,valid_at=DAY).memory(recall) == later
        assert db.snapshot(commit=closed).inspect_lake() == published
    with OntoBase.open(target,tenant=7,principal="reader",namespace="other") as db:
        assert db.snapshot(commit=closed,valid_at=DAY).memory(recall) == []
    return {"samples":len(values),"transitions":transitions,"silence_ns":60,
            "max_sample_gap_ns":config["max_sample_gap"],"gap_cursor_unchanged":True,
            "other_namespace_recalled":0,"earlier_weights":early_weights,
            "one_day_weights":late_weights,"history_probes":len(audit),"lake_files":files["files"],
            "bundle_root":receipt["root"],"reopened":True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--offline",action="store_true")
    mode.add_argument("--serve",action="store_true",help="serve the recovered database over native MCP stdio")
    parser.add_argument("--cli",default="ontobase")
    opts = parser.parse_args()
    with TemporaryDirectory() as scratch:
        work = Path(scratch)
        report = observe(work)
        if opts.serve:
            print(json.dumps(report),file=sys.stderr)
            subprocess.run([opts.cli,"--db",str(work/"restored"),"--tenant","7","serve","--memory","--archives"],check=True)
        else:
            display(report)


if __name__ == "__main__":
    ensure_assertions()
    main()
