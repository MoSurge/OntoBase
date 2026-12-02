"""Run outside the source tree using an installed wheel; only the stdlib is required."""
import asyncio
import base64
import pathlib
import sys
import tempfile
import threading

from ontobase import AsyncOntoBase, OntoBase, OntoBaseError, ShapeViolation


def word(kind, sequence):
    return f"{(kind << 56) | (1 << 40) | sequence:016x}"


A, B, C = [word(2, i) for i in (1, 2, 3)]
CLASS = word(1, 1)
TYPE, LINK, NAME, BODY = [f"{i:08x}" for i in (1, 2, 3, 4)]


def leb(n):
    out = bytearray()
    while n >= 128:
        out.append(128 | (n & 127))
        n >>= 7
    out.append(n)
    return bytes(out)


def receipt_module():
    # (memory (export "memory") 1) ; data at 4096 ; onto_action returns packed offset/size
    def section(tag, body):
        return bytes([tag]) + leb(len(body)) + body
    body = b"OBK1\x00\x00\x00\x02ok\x00\x00\x00\x00"
    func = b"\x00\x42" + leb((4096 << 32) + len(body)) + b"\x0b"
    return (b"\x00asm\x01\x00\x00\x00" + section(1, b"\x01\x60\x01\x7f\x01\x7e")
            + section(3, b"\x01\x00") + section(5, b"\x01\x00\x01")
            + section(7, b"\x02\x06memory\x02\x00\x0bonto_action\x00\x00")
            + section(10, b"\x01" + leb(len(func)) + func)
            + section(11, b"\x01\x00\x41\x80\x20\x0b" + leb(len(body)) + body))


def model(digest):
    props = {str(i): {"name": name, "datatype": dt} for i, name, dt in
             [(1, "type", "node"), (2, "links", "node"), (3, "name", "utf8"), (4, "body", "utf8")]}
    return {"format_version": 1, "epoch": 1, "tbox": {"classes": {str(int(CLASS, 16)): "Record"}, "predicates": props},
            "rbox": {"transitive": [2], "functional": [3]},
            "cbox": {"shapes": [{"id": "SingleName", "target_classes": [int(CLASS, 16)],
                                  "properties": [{"path": [{"Forward": 3}], "max_count": 1}]}]},
            "abox": {"type_predicate": 1},
            "anchors": [{"owner_class": int(CLASS, 16), "predicate": 4, "model": "7", "kind": "full_text"}],
            "actions": [{"name": "ack", "input_class": int(CLASS, 16), "preconditions": [], "risk": "auto_commit",
                         "module_digest": list(bytes.fromhex(digest)), "wire": {"encoder": "ordered-be-v1", "fields": []}}]}


def row(i, s, p, o, **fields):
    return {"op": "insert", "fact_id": word(3, i), "subject": s, "predicate": p,
            "object": o, "valid_start_ns": "0", **fields}


GQL = "MATCH (a)-[e:links]->(b) RETURN b.name AS dst"
PGQ = "SELECT dst FROM GRAPH_TABLE(g MATCH (a)-[e:links]->(b) COLUMNS (b.name AS dst))"


def run_sync(path):
    with OntoBase.open(path) as db:
        schema_commit = db.define_schema(model(db.install_module(receipt_module())))
        edits = [row(i, n, TYPE, {"node": CLASS}) for i, n in enumerate((A, B, C), 1)]
        edits += [row(4, A, LINK, {"node": B}), row(5, B, LINK, {"node": C}),
                  row(6, B, NAME, {"text": "Beta"}), row(7, C, NAME, {"text": "Gamma"}),
                  row(8, A, BODY, {"text": "archived instruction"}, field={
                      "kind": "text", "model_id": 7, "body": "archived instruction"})]
        epoch = db.write(edits, expected_head=schema_commit)
        assert db.wait_entailed(epoch) == epoch
        view = db.snapshot(commit=epoch, valid_at=0)
        query = view.query("gql", GQL)
        assert query["rows"] and query == view.query("pgq", PGQ)
        proof = view.explain(A, LINK, {"node": C})
        assert proof["proofs"] and proof["proofs"][0]["tree"]["premises"]
        try:
            db.write([row(9, B, NAME, {"text": "second"})], expected_head=epoch)
        except ShapeViolation as exc:
            assert exc.violations[0]["focus_node"] == B
        else:
            raise AssertionError("SHACL accepted a second name")
        assert db.snapshot(valid_at=0).commit == epoch
        with view.decision(host_event=db.independent_host_event()) as d:
            assert d.ground({"text": "archived"})["hits"][0]["entity"] == A
            ctx = d.expand([{"id": A, "weight": 1}], A, 8192)
            assert ctx["status"] in ("Optimal", "Feasible")
            assert 0 < ctx["tokens"] == len(ctx["context_ndjson"].encode()) <= 8192
            assert d.invoke("ack", A, {}, "tainted") == {"status": "hitl_approval_required"}
        with view.decision() as d:
            result = d.simulate({"subject": A, "predicate": LINK}, [{
                "op": "retract", "triple": {"subject": A, "predicate": LINK, "object": {"node": B}},
                "fact_id": word(3, 4), "valid_start_ns": "0"}])
            assert result["removed"] and not result["added"]
        assert view.query("gql", GQL) == query
        with view.decision(host_event=db.independent_host_event()) as d:
            first = d.invoke("ack", A, {}, "clean")
            assert first["status"] == "completed" and base64.b64decode(first["receipt_b64"]) == b"ok"
            assert d.invoke("ack", A, {}, "clean") == first
        # The synchronous native wait can only finish if another Python thread
        # acquires the GIL and publishes the next source epoch on this database.
        written = []
        def publish():
            written.append(db.write([row(10, A, NAME, {"text": "Alpha"})], expected_head=epoch))

        writer = threading.Timer(0.1, publish)
        writer.start()
        try:
            assert db.wait_entailed(epoch + 1, timeout_ms=10_000) == epoch + 1
        finally:
            writer.join()
        assert written == [epoch + 1]
    with OntoBase.open(path) as reopened:
        view = reopened.snapshot(commit=epoch, valid_at=0)
        assert view.query("gql", GQL) == query
        with view.decision(host_event=reopened.independent_host_event()) as d:
            assert d.invoke("ack", A, {}, "clean") == first
    with OntoBase.open(path, principal="reader") as reader:
        try:
            reader.independent_host_event()
        except OntoBaseError as exc:
            assert exc.code == "PermissionDenied"
        else:
            raise AssertionError("reader issued an operator capability")
    return epoch, query


async def run_async(path, epoch, expected):
    async with AsyncOntoBase.open(path) as db:
        view = await db.snapshot(commit=epoch, valid_at=0)
        assert await view.query("pgq", PGQ) == expected
        async with await view.decision() as d:
            assert (await d.ground({"text": "archived"}))["hits"]
        task = asyncio.create_task(db.wait_entailed(epoch + 1000, timeout_ms=20_000))
        await asyncio.sleep(0.05)
        task.cancel()
        try:
            await asyncio.wait_for(task, 2)
        except asyncio.CancelledError:
            pass
        else:
            raise AssertionError("expected cancellation of in-flight Rust wait")
        assert await db.wait_entailed(epoch) >= epoch


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        database = pathlib.Path(folder) / "db"
        commit, rows = run_sync(database)
        asyncio.run(run_async(database, commit, rows))
    print(sys.version.split()[0], "PASS: schema/SHACL, pinned PGQ=GQL, proof, ground, PPR/PCST, "
          "What-If, taint, clean Wasm receipt/retry/reopen, synchronous GIL release, asyncio cancellation")
