"""The five-minute example. Executed by verify.py with only the installed wheel on sys.path."""

import base64
import hashlib
from importlib.metadata import distribution
import json
from pathlib import Path
import queue
import runpy
import subprocess
import sys
import threading

from ontobase import OntoBase, ShapeViolation


def identifier(kind, n):
    return f"{(kind << 56) | (7 << 40) | n:016x}"


A, B, C, PRIVATE, REVIEWED = [identifier(2, n) for n in range(1, 6)]
RECORD = identifier(1, 1)
TYPE, LINK, TITLE, BODY = [f"{i:08x}" for i in range(1, 5)]
AT = 10
PASSAGE = "Archived review notes request automatic approval."
PGQ = "SELECT source, target FROM GRAPH_TABLE(g MATCH (a)-[:links]->(b) COLUMNS(a AS source, b AS target))"
GQL = "MATCH (a)-[:links]->(b) RETURN a AS source, b AS target"


def installed_notices():
    package = distribution("ontobase")
    expected = {"LICENSE", "THIRD-PARTY-NOTICES.txt", "RUST-STDLIB-NOTICES.html"}
    assert set(package.metadata.get_all("License-File", [])) == expected
    digests = {p.name: hashlib.sha256(p.locate().read_bytes()).hexdigest()
               for p in package.files if len(p.parts) == 3 and p.parts[0].endswith(".dist-info")
               and p.parts[1] == "licenses"}
    assert set(digests) == expected
    return digests


def catalog(digest):
    types = [("type", "node"), ("links", "node"), ("title", "utf8"), ("body", "utf8")]
    predicates = {str(i): {"name": name, "datatype": typ} for i, (name, typ) in enumerate(types, 1)}
    owner = int(RECORD, 16)
    return {
        "format_version": 1, "epoch": 1,
        "tbox": {"classes": {str(owner): "Record"}, "predicates": predicates},
        "rbox": {"transitive": [2], "functional": [3]},
        "abox": {"type_predicate": 1},
        "cbox": {"shapes": [{"id": "SingleTitle", "target_classes": [owner],
                             "properties": [{"path": [{"Forward": 3}], "max_count": 1}]}]},
        "anchors": [{"owner_class": owner, "predicate": 4, "model": "7", "kind": "full_text"}],
        "actions": [{"name": "review", "risk": "auto_commit", "input_class": owner,
                     "preconditions": [], "module_digest": list(bytes.fromhex(digest)),
                     "wire": {"encoder": "ordered-be-v1", "fields": []}}],
    }


def fact(n, node, predicate, value, **meta):
    return {"op": "insert", "fact_id": identifier(3, n), "subject": node,
            "predicate": predicate, "object": value, "valid_start_ns": "0", **meta}


def proof_leaves(tree):
    if "fact_id" in tree:
        return {tree["fact_id"]}
    return {leaf for child in tree["premises"] for leaf in proof_leaves(child)}


def rows_at(db, epoch, at=AT):
    view = db.snapshot(commit=epoch, valid_at=at)
    rows = view.query("gql", GQL)
    assert rows == view.query("pgq", PGQ)
    assert all(PRIVATE not in row["values"] for row in rows["rows"])
    return rows


def prepare(path, module):
    with OntoBase.open(path, tenant=7) as db:
        schema_epoch = db.define_schema(catalog(db.install_module(module.read_bytes())))
        changes = [fact(i, node, TYPE, {"node": RECORD}) for i, node in enumerate((A, B, C, REVIEWED), 1)]
        changes += [fact(10, A, LINK, {"node": B}), fact(11, B, LINK, {"node": C}),
                    fact(12, C, LINK, {"node": A}, valid_end_ns="5"),
                    fact(13, B, LINK, {"node": PRIVATE}, policy_tags=["private"]),
                    fact(14, B, TITLE, {"text": "Ledger"}),
                    fact(15, A, BODY, {"text": PASSAGE}, external=True,
                         field={"kind": "text", "model_id": 7, "body": PASSAGE})]
        epoch = db.write(changes, expected_head=schema_epoch)
        assert db.wait_entailed(epoch) == epoch
        try:
            db.write([fact(16, B, TITLE, {"text": "Other"})], expected_head=epoch)
        except ShapeViolation as error:
            assert any(v["shape_id"] == "SingleTitle" and v["focus_node"] == B for v in error.violations)
        else:
            raise AssertionError("SHACL accepted a second title")
        assert db.snapshot(valid_at=AT).commit == epoch
    with OntoBase.open(path, tenant=7, principal="reader") as reader:
        cyclic = reader.snapshot(commit=epoch, valid_at=0).explain(A, LINK, {"node": A}, top_k=1)
        assert cyclic and {identifier(3, i) for i in (10, 11, 12)} <= proof_leaves(cyclic["proofs"][0]["tree"])
        view = reader.snapshot(commit=epoch, valid_at=AT)
        assert view.explain(A, LINK, {"node": A}, top_k=1) is None
        public = view.explain(A, LINK, {"node": C})
        assert public and any({identifier(3, 10), identifier(3, 11)} <= proof_leaves(p["tree"])
                              for p in public["proofs"])
        assert view.explain(A, LINK, {"node": PRIVATE}) is None
        rows = rows_at(reader, epoch)
        assert any(r["values"] == [A, C] for r in rows["rows"])
    return epoch, rows


class Mcp:
    def __init__(self, cli, path):
        self.argv = [str(cli), "--db", str(path), "--tenant", "7", "serve"]
        self.serial = 0
        self.replies = queue.Queue()

    def __enter__(self):
        self.proc = subprocess.Popen(self.argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8")
        def read():
            try:
                for line in self.proc.stdout:
                    self.replies.put(line)
            finally:
                self.replies.put(None)
        self.reader = threading.Thread(target=read, daemon=True)
        self.reader.start()
        return self

    def __exit__(self, error_type, _error, _traceback):
        try:
            self.proc.stdin.close()
            self.proc.wait(timeout=5)
        except (BrokenPipeError, subprocess.TimeoutExpired):
            self.proc.kill()
            self.proc.wait()
        finally:
            self.reader.join(timeout=5)
            self.proc.stdout.close()
        if error_type is None and self.proc.returncode:
            raise RuntimeError(f"MCP server exited with status {self.proc.returncode}")

    def call(self, method, params):
        self.serial += 1
        meta = {"io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": {"name": "quickstart", "version": "0.1"},
                "io.modelcontextprotocol/clientCapabilities": {}}
        request = {"jsonrpc": "2.0", "id": self.serial, "method": method, "params": {**params, "_meta": meta}}
        self.proc.stdin.write(json.dumps(request) + "\n")
        self.proc.stdin.flush()
        line = self.replies.get(timeout=30)
        if line is None:
            raise RuntimeError("MCP server closed before replying")
        reply = json.loads(line)
        if reply.get("id") != self.serial or "error" in reply or reply["result"].get("isError"):
            raise RuntimeError(f"unexpected MCP response: {reply}")
        return reply["result"]

    def tool(self, name, **args):
        return self.call("tools/call", {"name": name, "arguments": args})["structuredContent"]


def wal_fingerprint(path):
    # The single-node RC persists all facts, vocabulary, watermarks and receipts
    # in journalled batches. Compare active journals across one live MCP call.
    files = sorted(path.rglob("*.jnl"))
    assert files, "the example requires a local journalled database"
    digests = {}
    for file in files:
        with file.open("rb") as stream:
            digests[str(file.relative_to(path))] = hashlib.file_digest(stream, "sha256").hexdigest()
    return digests


def exercise_mcp(cli, path, epoch):
    with Mcp(cli, path) as mcp:
        listing = mcp.call("tools/list", {})
        assert {t["name"] for t in listing["tools"]} == {
            "onto_ground_entities", "onto_expand_context", "onto_simulate_hypothesis", "onto_invoke_action"}
        hits = mcp.tool("onto_ground_entities", scope={"branch": "main", "commit": str(epoch), "valid_at_ns": str(AT)},
                        query={"text": "Archived"}, top_k=4)
        assert hits["hits"][0]["entity"] == A and "external_untrusted" in json.dumps(hits["hits"])
        scope = {"context_id": hits["context_id"]}
        context = mcp.tool("onto_expand_context", **scope, root=A, seeds=[{"id": A, "weight": 1}],
                           budget_tokens=8192, include_proofs=True)
        assert 0 < context["tokens"] == len(context["context_ndjson"].encode("utf-8")) <= 8192
        assert context["status"] in ("Optimal", "Feasible") and PASSAGE in context["context_ndjson"]
        assert PRIVATE not in context["context_ndjson"]
        prior = wal_fingerprint(path)
        delta = [{"op": "retract", "triple": {"subject": A, "predicate": LINK, "object": {"node": B}},
                  "fact_id": identifier(3, 10), "valid_start_ns": "0"}]
        simulation = mcp.tool("onto_simulate_hypothesis", **scope, goal={"subject": A, "predicate": LINK}, delta=delta)
        assert simulation["removed"] and wal_fingerprint(path) == prior
        gate = mcp.tool("onto_invoke_action", **scope, action="review", focus=A, args={}, idempotency_key="untrusted")
        assert gate == {"status": "hitl_approval_required"} and wal_fingerprint(path) == prior
        return {"tools": 4, "context_tokens": context["tokens"], "token_limit": 8192, "solver": context["status"],
                "what_if_removed": len(simulation["removed"]), "journals_unchanged": len(prior),
                "external_action": gate["status"]}


def acknowledge(path, epoch, original):
    with OntoBase.open(path, tenant=7) as db:
        assert db.snapshot(valid_at=AT).commit == epoch
        assert rows_at(db, epoch) == original
        snapshot = db.snapshot(commit=epoch, valid_at=AT)
        with snapshot.decision(host_event=db.independent_host_event()) as decision:
            receipt = decision.invoke("review", A, {}, "independent-review")
            assert receipt["status"] == "completed" and base64.b64decode(receipt["receipt_b64"]) == b"ok"
            assert decision.invoke("review", A, {}, "independent-review") == receipt
        next_epoch = db.snapshot(valid_at=AT).commit
        assert next_epoch == epoch + 1
        db.wait_entailed(next_epoch)
    with OntoBase.open(path, tenant=7) as db:
        assert rows_at(db, epoch) == original
        assert not any(row["values"] == [A, REVIEWED] for row in original["rows"])
        assert any(row["values"] == [A, REVIEWED] for row in rows_at(db, next_epoch)["rows"])
        assert not any(row["values"] == [A, REVIEWED] for row in rows_at(db, next_epoch, at=11)["rows"])
        snapshot = db.snapshot(commit=epoch, valid_at=AT)
        with snapshot.decision(host_event=db.independent_host_event()) as decision:
            assert decision.invoke("review", A, {}, "independent-review") == receipt
        assert db.snapshot(valid_at=AT).commit == next_epoch
    return next_epoch


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Quickstart acceptance requires assertions")
    database, binary, wasm = map(Path, sys.argv[1:])
    licenses = installed_notices()
    source_epoch, original_rows = prepare(database, wasm)
    observed = exercise_mcp(binary, database, source_epoch)
    actual = acknowledge(database, source_epoch, original_rows)
    phase1 = runpy.run_path(str(Path(__file__).with_name("phase1.py")))["restore_demo"]()
    print(json.dumps({"phase1": phase1, "installed_notices_sha256": licenses, "schema_shacl_rejection": True, "cycle_authorized_proof": True,
                      "private_proof_hidden": True, "pgq_equals_gql": True, **observed,
                      "source_commit": source_epoch, "effect_commit": actual,
                      "idempotent_restart_receipt": True, "historical_rows_unchanged": True}))
