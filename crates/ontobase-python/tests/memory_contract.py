"""Release transport contract, using a built CLI and the installed embedded SDK."""
import argparse
import base64
import contextlib
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import urllib.request

from ontobase import OntoBase


NODE = "0200010000000001"
PREDICATE = "0000001e"
ON = "108000000000000001"
META = {"io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "memory-contract", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": {}}
CONFIG = {"partition": "sensor-01", "subject": "0200010000000002", "predicate": PREDICATE,
          "on_hex": ON, "unit": "milli", "version": 1, "low": 3, "high": 7,
          "window_ns": 2, "enter_ns": 2, "recover_ns": 2, "sample_period_ns": 1,
          "max_sample_gap": 4, "max_window_samples": 16, "checkpoint_every": 100}
def seed(path):
    # Reuse the checked-in extraction/SHACL model with its route assigned to
    # the embedded instance's tenant. The stream gets its own managed slot.
    fixture = Path(__file__).resolve().parents[2] / "ontobase-runtime/tests/chk08/ontology.json"
    schema = fixture.read_text(encoding="utf-8")
    for n in (1, 2, 3):
        schema = schema.replace(str(int("0100070000000000", 16) + n),
                                str(int("0100010000000000", 16) + n))
    model = json.loads(schema)
    model["functional_at_time"] = [30]
    model["tbox"]["predicates"]["30"] = {"name": "managedFlag", "datatype": "int64"}
    with OntoBase.open(str(path)) as db:
        return int(db.define_schema(model))


def slot(key, at, value):
    return {"op": "slot_transition", "key": key, "subject": NODE,
            "predicate": PREDICATE, "at_ns": str(at), "value_hex": value}


def test_lifecycle(call, first):
    activated = call(first, slot("enter", 0, ON))
    e = int(activated["commit"])
    closed = call(e, slot("close", 5, None))
    e2 = int(closed["commit"])
    regenerated = call(e2, slot("regenerate", 5, ON))
    e3 = int(regenerated["commit"])
    assert first < e < e2 < e3
    return tiers(call, e3)


def tiers(call, epoch, panels=None):
    def output(receipt):
        return base64.urlsafe_b64decode(receipt["output"] + "===")
    episode = call(epoch, {"op": "episode_append", "session": "portability", "event": "first",
                           "start_ns": "0", "end_ns": None, "predicate": "00000004", "model_id": 1,
                           "text": "A recorded observation", "links": []})
    e = int(episode["commit"])
    raw = output(episode)
    assert len(raw) == 16
    passage, body = raw[:8].hex(), raw[8:].hex()
    ids = [body]
    for pred, template in [("00000005", None), ("00000009", "Paper")]:
        receipt = call(e, {"op": "memory_consolidate", "subject": "020001000000003c",
                           "class": "0100010000000001", "predicate": pred, "version": 1,
                           "key": pred, "document": {"identity": ["record"], "title": ["analysis"],
                                                     "status": ["draft"]}, "start_ns": "0",
                           "end_ns": None, "sources": [{"passage": passage, "body": body,
                                                       "evidence": []}], "catalog_template": template})
        e = int(receipt["commit"])
        ids.append(output(receipt).hex())
    recall = {"op": "memory_recall", "fact_ids": ids}
    prior = call(e, recall)
    assert {r["tier"]["type"] for r in prior} == {"episodic", "semantic", "procedural"}, prior
    assert all(r["trust"] == "ExternalUntrusted" for r in prior)
    assert sum(len(r["proofs"]) for r in prior) == 2
    receipt = call(e, {"op": "episode_end", "passage": passage, "body": body,
                       "end_ns": None, "key": "withdraw-episode"})
    after = int(receipt["commit"])
    assert call(after, recall) == []
    assert call(e, recall) == prior
    if panels is not None:
        panels.extend([(e, recall, prior), (after, recall, [])])
    return after


def restore_memory(base):
    panels = []
    archive = base / "self-contained-memory"
    target = base / "restored-memory"
    with tempfile.TemporaryDirectory(dir=base) as private:
        directory = Path(private)
        source = directory / "source"
        epoch = seed(source)
        with OntoBase.open(source) as db:
            def call(e, op):
                return db.snapshot(commit=e, valid_at=0).memory(op)
            epoch = tiers(call, epoch, panels)
            db.snapshot(commit=epoch, valid_at=0).bind_stream(directory / "original-raw", CONFIG)
            epoch = telemetry(call, epoch)
            exported = db.snapshot(commit=epoch).export_bundle(archive)
        with OntoBase.open(source, principal="reader") as low:
            low_views = [low.snapshot(commit=e, valid_at=0).memory(op) for e, op, _ in panels]

    with OntoBase.open(target) as db:
        assert db.snapshot().import_bundle(archive, key="memory-restore")["root"] == exported["root"]
    with OntoBase.open(target) as db:
        for e, op, output in panels:
            assert db.snapshot(commit=e, valid_at=0).memory(op) == output
        snap = db.snapshot(commit=epoch, valid_at=0)
        snap.bind_stream(base / "restored-raw", CONFIG)
        assert snap.memory({"op": "telemetry_receipt", "partition": "sensor-01"})["processed"] == "5"
        event = {"op": "telemetry_submit", "partition": "sensor-01", "seq": "5", "at_ns": "15",
                 "value": "9"}
        assert snap.memory(event)["outcome"]["kind"] == "duplicate"
        assert snap.memory(dict(event, seq="6", at_ns="16"))["processed"] == "6"
        assert db.snapshot().commit == epoch
    with OntoBase.open(target, principal="reader") as low:
        assert [low.snapshot(commit=e, valid_at=0).memory(op) for e, op, _ in panels] == low_views
    print("portable_tiers=3 memory_history_projections=4 source_removed=1 raw_spool_removed=1 "
          "fresh_spool_duplicate=1 fresh_spool_continuation=1", flush=True)


def telemetry(call, e):
    for seq in range(6):
        event = {"op": "telemetry_submit", "partition": "sensor-01",
                 "seq": str(seq), "at_ns": str(10 + seq), "value": "9"}
        result = call(e, event)
        if result["outcome"]["kind"] == "enter":
            e = int(result["outcome"]["receipt"]["commit"])
        assert result["processed"] == str(seq)
    status = call(e, {"op": "telemetry_receipt", "partition": "sensor-01"})
    assert status["processed"] == "5" and status["confirmed"] is not None
    return e


def local_python(db_path, raw, e):
    with OntoBase.open(str(db_path)) as db:
        def call(epoch, operation):
            return db.snapshot(commit=epoch, valid_at=0).memory(operation)
        e = test_lifecycle(call, e)
        db.snapshot(commit=e, valid_at=0).bind_stream(raw, CONFIG)
        return telemetry(call, e)


def local_cli(bin_path, db_path, directory, e):
    config = directory / "stream.json"
    config.write_text(json.dumps(CONFIG), encoding="utf-8")
    op = directory / "operation.json"

    def call(epoch, operation):
        op.write_text(json.dumps(operation), encoding="utf-8")
        cmd = [str(bin_path), "--db", str(db_path), "memory", "--commit", str(epoch),
               "--valid-at-ns", "0"]
        if operation["op"].startswith("telemetry"):
            cmd += ["--stream-config", str(config)]
        result = subprocess.run(cmd + [str(op)], text=True, capture_output=True, timeout=90)
        if result.returncode:
            raise RuntimeError(result.stderr)
        return json.loads(result.stdout)
    return telemetry(call, test_lifecycle(call, e))


@contextlib.contextmanager
def server(bin_path, db, config, http, writer):
    cmd = [str(bin_path), "--db", str(db), "serve", "--memory"]
    if writer:
        cmd += ["--memory-writes", "--stream-config", str(config)]
    if http:
        cmd += ["--listen", "127.0.0.1:0"]
    token = secrets.token_hex(32)
    proc = subprocess.Popen(cmd, text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, env={**os.environ, "ONTOBASE_MCP_TOKEN": token})
    try:
        addr = None
        if http:
            line = proc.stderr.readline()
            if "listening on" not in line:
                raise RuntimeError(line or "HTTP listener did not start")
            addr = line.rstrip().split()[-1]
        counter = 0
        def invoke(method, params):
            nonlocal counter
            counter += 1
            msg = {"id": counter, "jsonrpc": "2.0", "method": method,
                   "params": {**params, "_meta": META}}
            if not http:
                proc.stdin.write(json.dumps(msg) + "\n")
                proc.stdin.flush()
                raw = proc.stdout.readline()
            else:
                headers = {"Authorization": "Bearer " + token, "Origin": "http://" + addr,
                           "Content-Type": "application/json", "Accept": "application/json, text/event-stream",
                           "MCP-Protocol-Version": META["io.modelcontextprotocol/protocolVersion"],
                           "MCP-Method": method}
                req = urllib.request.Request("http://" + addr + "/mcp",
                                             data=json.dumps(msg).encode(), headers=headers)
                with urllib.request.urlopen(req, timeout=60) as response:
                    raw = response.read().decode()
                if raw.startswith("event:"):
                    raw = next(line[5:].strip() for line in raw.splitlines() if line.startswith("data:"))
            if not raw:
                raise RuntimeError("server returned EOF")
            response = json.loads(raw)
            assert response["id"] == counter and "error" not in response, response
            return response["result"]
        yield invoke
    finally:
        if http:
            proc.terminate()
        else:
            proc.stdin.close()
        try:
            proc.wait(timeout=15)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        proc.stdout.close()
        proc.stderr.close()


def mcp(bin_path, db_path, directory, e, http):
    cfg = directory / "mcp-config.json"
    cfg.write_text(json.dumps(CONFIG), encoding="utf-8")
    def params(epoch, op):
        return {"commit": str(epoch), "valid_at": "0", "operation": op}
    with server(bin_path, db_path, cfg, http, False) as invoke:
        discovery = invoke("server/discover", {})
        assert "io.ontobase/memory-v1" in discovery["capabilities"]["experimental"]
        denied = invoke("ontobase/memory", params(e, slot("bad", 0, ON)))
        assert denied.get("isError") or denied.get("resultType") == "error", denied
    with server(bin_path, db_path, cfg, http, True) as invoke:
        def call(epoch, op):
            reply = invoke("ontobase/memory", params(epoch, op))
            assert not reply.get("isError") and reply.get("resultType") == "complete", reply
            return reply["structuredContent"]
        return telemetry(call, test_lifecycle(call, e))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as root:
        path = Path(root)
        for mode in ("python", "cli", "stdio", "http"):
            db = path / (mode + "-db")
            before = seed(db)
            if mode == "python":
                after = local_python(db, path / "input", before)
            elif mode == "cli":
                after = local_cli(args.binary, db, path, before)
            else:
                after = mcp(args.binary, db, path, before, mode == "http")
            assert after >= before + 3
            print(json.dumps({"transport": mode, "activated_closed_reactivated": 3,
                              "samples": 6, "last_sequence": 5, "head": after}), flush=True)
        restore_memory(path)
    print("transports=4 timeline_mutations=12 raw_samples=24 denied_mcp_writes=2 "
          "memory_tiers_checked=12 before_after_historical_recalls=12 exit_code=0")


if __name__ == "__main__":
    main()
