"""Exercise Phase 1 through the installed wheel, including recovery without the source."""

import base64
import json
from pathlib import Path
from tempfile import TemporaryDirectory

from ontobase import OntoBase


def ident(kind, ordinal):
    return f"{(kind << 56) | (7 << 40) | ordinal:016x}"


PAPER, PASSAGE_CLASS = ident(1, 1), ident(1, 2)
PASSAGE, SENSOR, HUB = (ident(2, i) for i in (1, 2, 3))
BODY_FACT = ident(3, 2)
QUERY = "MATCH (a)-[:related*1..2]->(b) WHERE a=$x RETURN b"
CONFIG = {"partition": "meter", "subject": SENSOR, "predicate": "0000001e",
          "on_hex": "108000000000000001", "unit": "milli", "version": 1, "low": 3, "high": 7,
          "window_ns": 2, "enter_ns": 2, "recover_ns": 2, "sample_period_ns": 1,
          "max_sample_gap": 4, "max_window_samples": 16, "checkpoint_every": 100}
MODEL = Path(__file__).resolve().parents[1] / "crates/ontobase-runtime/tests/chk08/ontology.json"


def catalog():
    model = json.loads(MODEL.read_text(encoding="utf-8"))
    model["tbox"]["predicates"].update({
        "30": {"name": "alert", "datatype": "int64"}, "31": {"name": "related", "datatype": "node"},
        "32": {"name": "reading", "datatype": "int64"}})
    model["rbox"]["transitive"] = [31]
    model["functional_at_time"] = [30]
    model["vector_slots"] = [{"owner_class": int(PASSAGE_CLASS, 16), "predicate": 32,
                              "model": "sensor-v1", "physical_model_id": 8,
                              "format": {"dense": {"dimensions": 2, "bit_width": 4, "metric": "squared_l2"}}}]
    return model


def fact(n, subject, pred, value, **extra):
    return {"op": "insert", "fact_id": ident(3, n), "subject": subject, "predicate": f"{pred:08x}",
            "object": value, "valid_start_ns": "0", **extra}


def slot_hits(snapshot):
    with snapshot.decision() as decision:
        result = decision.ground({"slots": [{"modality": "dense", "predicate": "00000020",
                                             "model_id": "sensor-v1", "values": [0.0, 1.0]}]}, top_k=1)
    assert [h["entity"] for h in result["hits"]] == [PASSAGE], result
    assert {(f["fact_id"], f["trust"]) for f in result["hits"][0]["evidence"]} == {
        (ident(3, 1), "user_direct"), (ident(3, 4), "external_untrusted")
    }
    return result["hits"]


def check_files(directory, published):
    alignment = json.loads((directory / "alignment.json").read_text(encoding="utf-8"))
    assert int(alignment["source"]["epoch"]) == int(published["commit"])
    tables = {}
    for binding in alignment["tables"]:
        name = binding["name"]
        root = directory / name
        version = int((root / "metadata/version-hint.text").read_text())
        metadata = json.loads((root / f"metadata/v{version}.metadata.json").read_text(encoding="utf-8"))
        snapshot = int(published[name])
        assert binding["snapshot-id"] == metadata["current-snapshot-id"] == snapshot
        assert binding["table-uuid"] == metadata["table-uuid"] and metadata["format-version"] == 3
        current, = [row for row in metadata["snapshots"] if row["snapshot-id"] == snapshot]
        assert metadata["next-row-id"] == current["first-row-id"] + current["added-rows"]
        for relative, magic, footer in (
            (f"metadata/snap-{snapshot}.avro", b"Obj\x01", None),
            (f"metadata/{snapshot}-m0.avro", b"Obj\x01", None),
            (f"data/{snapshot}.parquet", b"PAR1", b"PAR1"),
            (f"metadata/{snapshot}.puffin", b"PFA1", b"PFA1"),
        ):
            with (root / relative).open("rb") as stream:
                assert stream.read(len(magic)) == magic, relative
                if footer:
                    stream.seek(-len(footer), 2)
                    assert stream.read() == footer, relative
        tables[name] = {"snapshot": snapshot, "rows": current["added-rows"]}
    assert set(tables) == {"objects_shredded", "facts_stated", "facts_inferred"}
    assert all(t["rows"] > 0 for t in tables.values())
    return tables


def consolidate(db, epoch):
    def apply(operation):
        return db.snapshot(commit=epoch, valid_at=0).memory(operation)

    episode = apply({"op": "episode_append", "session": "meter", "event": "service",
                     "start_ns": "0", "end_ns": None, "predicate": "00000004", "model_id": 1,
                     "text": "The maintenance observation.", "links": []})
    epoch = int(episode["commit"])
    raw = base64.urlsafe_b64decode(episode["output"] + "===")
    assert len(raw) == 16
    passage, body = raw[:8].hex(), raw[8:].hex()
    ids = [body]
    for pred, template in [("00000005", None), ("00000009", "Paper")]:
        result = apply({"op": "memory_consolidate", "subject": ident(2, 60), "class": PAPER,
                        "predicate": pred, "version": 1, "key": pred, "catalog_template": template,
                        "document": {"identity": ["record"], "title": ["analysis"], "status": ["draft"]},
                        "start_ns": "0", "end_ns": None,
                        "sources": [{"passage": passage, "body": body, "evidence": []}]})
        epoch = int(result["commit"])
        ids.append(base64.urlsafe_b64decode(result["output"] + "===").hex())
    recall = {"op": "memory_recall", "fact_ids": ids}
    rows = apply(recall)
    assert {r["tier"]["type"] for r in rows} == {"episodic", "semantic", "procedural"}
    assert all(r["trust"] == "ExternalUntrusted" for r in rows)
    return epoch, recall, rows


def read_paths(db, commit):
    return db.snapshot(commit=commit).query("gql", QUERY, {"x": PASSAGE})


def restore_demo():
    with TemporaryDirectory(prefix="onto-phase1-") as scratch:
        base = Path(scratch)
        bundle = base / "bundle"
        with TemporaryDirectory(dir=base) as private:
            work = Path(private)
            source = work / "source"
            with OntoBase.open(source, tenant=7) as db:
                epoch = db.define_schema(catalog())
                body = "Public sensor maintenance notes."
                first = db.write([
                    fact(1, PASSAGE, 1, {"node": PASSAGE_CLASS}),
                    fact(2, PASSAGE, 4, {"text": body}, external=True,
                         field={"kind": "text", "model_id": 1, "body": body}),
                    fact(3, PASSAGE, 31, {"node": SENSOR}),
                    fact(4, PASSAGE, 32, {"i64": "1"},
                         field={"kind": "dense", "model_id": 8, "values": [0.0, 1.0], "bit_width": 4}),
                ], expected_head=epoch)
                assert db.wait_entailed(first) == first
                view = db.snapshot(commit=first, valid_at=0)
                assert view.grammar(PAPER)["grammar"].startswith("%llguidance {}")
                request = dict(class_id=PAPER, passage=PASSAGE, body_fact=BODY_FACT,
                               document='{"identity":["maintenance"]}', query="maintenance",
                               idempotency_key="maintenance-note")
                extracted = view.extract(**request)
                assert extracted["disposition"] == "created" and view.extract(**request) == extracted
                epoch = db.write([fact(5, SENSOR, 31, {"node": HUB})], expected_head=int(extracted["commit"]))
                db.wait_entailed(epoch)
                epoch, recall, memories = consolidate(db, epoch)
                db.snapshot(commit=epoch, valid_at=0).bind_stream(work / "raw", CONFIG)
                transitions = []
                for seq, value in enumerate([9] * 6 + [0] * 6):
                    event = {"op": "telemetry_submit", "partition": "meter", "seq": str(seq),
                             "at_ns": str(10 + seq), "value": str(value)}
                    out = db.snapshot(commit=epoch, valid_at=0).memory(event)
                    assert out["processed"] == str(seq)
                    if "receipt" in out["outcome"] and out["outcome"]["receipt"]:
                        transitions.append(out["outcome"]["kind"])
                        epoch = int(out["outcome"]["receipt"]["commit"])
                assert transitions == ["enter", "recover"], transitions
                assert db.wait_entailed(epoch) == epoch
                old, new = (read_paths(db, e) for e in (first, epoch))
                assert {tuple(r["values"]) for r in old["rows"]} == {(SENSOR,)}
                assert {tuple(r["values"]) for r in new["rows"]} == {(SENSOR,), (HUB,)}
                hits = slot_hits(db.snapshot(commit=epoch, valid_at=0))
                tip = db.snapshot(commit=epoch)
                published = tip.export_lake()
                assert tip.inspect_lake() == published
                files = tip.lake_files(work / "lake")
                assert files["root"] == published["root"]
                tables = check_files(work / "lake", published)
                receipt = tip.export_bundle(bundle)
        assert not source.exists() and not work.exists()
        target = base / "restored"
        with OntoBase.open(target, tenant=7) as db:
            assert db.snapshot().commit == 0
            restored = db.snapshot().import_bundle(bundle, key="restore-maintenance")
            assert restored["root"] == receipt["root"]
        with OntoBase.open(target, tenant=7) as db:
            assert db.snapshot().commit == epoch
            assert read_paths(db, first) == old and read_paths(db, epoch) == new
            restored_view = db.snapshot(commit=epoch, valid_at=0)
            assert slot_hits(restored_view) == hits
            assert restored_view.memory(recall) == memories
            assert db.snapshot(commit=epoch).inspect_lake() == published
            restored_view.bind_stream(base / "new-raw", CONFIG)
            assert restored_view.memory(event)["outcome"]["kind"] == "duplicate"
            assert db.snapshot().commit == epoch
    return {"extraction": extracted["disposition"], "grammar": "llguidance", "model_slot_hits": len(hits),
            "memory_tiers": sorted(r["tier"]["type"] for r in memories),
            "telemetry_samples": seq + 1, "transitions": transitions, "replayed_sample": "duplicate",
            "lake_files": files["files"], "iceberg_v3": tables, "bundle_root": receipt["root"],
            "removed_source": True, "compared_commits": [first, epoch], "bounded_path_rows": [len(old["rows"]), len(new["rows"])]}


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Phase 1 acceptance requires assertions")
    print(json.dumps(restore_demo()))
