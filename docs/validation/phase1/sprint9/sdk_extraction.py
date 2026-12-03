"""Exercise the installed ABI3 wheel and the Release CLI against one real database."""

import argparse
import asyncio
from concurrent.futures import ThreadPoolExecutor
import hashlib
from importlib.metadata import distribution
import json
from pathlib import Path
import platform
import subprocess
from tempfile import TemporaryDirectory
import threading

from ontobase import AsyncOntoBase, OntoBase, OntoBaseError


ROOT = Path(__file__).resolve().parents[4]
MODEL = ROOT / "crates/ontobase-runtime/tests/chk08/ontology.json"


def word(kind, n):
    return f"{(kind << 56) | (7 << 40) | n:016x}"


PAPER, PASSAGE_TYPE = word(1, 1), word(1, 2)
PASSAGE, BODY_FACT = word(2, 1), word(3, 2)


def request(identity):
    return {"class_id": PAPER, "passage": PASSAGE, "body_fact": BODY_FACT,
            "document": json.dumps({"identity": [identity]}, separators=(",", ":")),
            "query": identity, "idempotency_key": identity}


def initialize(db):
    epoch = db.define_schema(json.loads(MODEL.read_text(encoding="utf-8")))
    body = "Public archival evidence for extraction."
    base = {"op": "insert", "subject": PASSAGE, "valid_start_ns": "0"}
    facts = [{**base, "fact_id": word(3, 1), "predicate": "00000001", "object": {"node": PASSAGE_TYPE}},
             {**base, "fact_id": BODY_FACT, "predicate": "00000004", "object": {"text": body},
              "field": {"kind": "text", "model_id": 1, "body": body}, "external": True}]
    epoch = db.write(facts, expected_head=epoch)
    assert db.wait_entailed(epoch) == epoch
    return epoch


def sync_run(path):
    with OntoBase.open(path, tenant=7) as db:
        initial = initialize(db)
        snap = db.snapshot(commit=initial, valid_at=0)
        grammar = snap.grammar(PAPER)
        assert grammar["dialect"] == "llguidance" and grammar["schema"] == "1"
        assert grammar["grammar"].startswith("%llguidance {}\nstart:") and len(grammar["digest"]) == 64
        assert snap.grammar(PAPER, "xgrammar")["grammar"].startswith("root ::=")
        schema = json.loads(snap.grammar(PAPER, "json-schema")["grammar"])
        assert "identity" in schema["anyOf"][0]["required"]
        for raw in ('{"identity":["one"],"identity":["two"]}', '{"identity":["one"],"body":["x"]}'):
            try:
                snap.extract(**{**request("bad-sync"), "document": raw})
            except OntoBaseError as e:
                assert e.code == "InvalidInput", e.details
            else:
                raise AssertionError("invalid sync extraction accepted")
        assert db.snapshot(valid_at=0).commit == initial
        result = snap.extract(**request("sync-publication"))
        assert result["disposition"] == "created"
        assert snap.extract(**request("sync-publication")) == result
        assert int(result["commit"]) == initial + 1
        print("sync: three dialects, duplicate key/domain refusals, one atomic creation, identical replay")
        return int(result["commit"]), grammar


async def async_run(path, epoch, grammar):
    async with AsyncOntoBase.open(path, tenant=7) as db:
        snap = await db.snapshot(commit=epoch, valid_at=0)
        assert await snap.grammar(PAPER) == grammar
        try:
            await snap.extract(**{**request("bad-async"), "document": '{"identity":[7]}'})
        except OntoBaseError as e:
            assert e.code == "InvalidInput", e.details
        else:
            raise AssertionError("invalid async extraction accepted")

        # Hold the only executor worker while the public SDK starts an
        # extraction. This fixes the pre-admission cancellation point without
        # a timing race, a patched DB or a delay in production code.
        loop = asyncio.get_running_loop()
        # asyncio.run() also shuts down this executor after the DB closes.
        loop.set_default_executor(ThreadPoolExecutor(max_workers=1))
        started, release = threading.Event(), threading.Event()

        def hold_worker():
            started.set()
            if not release.wait(10):
                raise RuntimeError("cancellation harness timed out")

        held = loop.run_in_executor(None, hold_worker)
        try:
            while not started.is_set():
                await asyncio.sleep(0)
            cancelled = asyncio.create_task(snap.extract(**request("cancelled-before-entry")))
            await asyncio.sleep(0)
            await asyncio.sleep(0)
            cancelled.cancel()
            await asyncio.sleep(0)
        finally:
            release.set()
        await held
        try:
            await asyncio.wait_for(cancelled, 5)
        except asyncio.CancelledError:
            pass
        else:
            raise AssertionError("pre-admission cancellation was lost")
        assert (await db.snapshot(valid_at=0)).commit == epoch
        result = await snap.extract(**request("async-publication"))
        assert result["disposition"] == "created"
        assert int(result["commit"]) == epoch + 1
        print("async: same grammar, typed rejection, queued cancellation with unchanged head, successful next request")
        return int(result["commit"])


def cli_run(cli, path, epoch, grammar):
    def call(*args):
        return subprocess.run([str(cli), "--db", str(path), "--tenant", "7", *args],
                              capture_output=True, text=True, encoding="utf-8", timeout=60)

    output = call("grammar", "--class", PAPER, "--commit", str(epoch), "--valid-at-ns", "0")
    assert output.returncode == 0, output.stderr
    assert json.loads(output.stdout) == grammar
    envelope = request("cli-publication")
    envelope["class"] = envelope.pop("class_id")
    input_file = path.parent / "extraction.json"
    args = ["extract", "--commit", str(epoch), "--valid-at-ns", "0", str(input_file)]
    input_file.write_text(json.dumps({**envelope, "document": '{"identity":["A"],"rank":["14"]}'}), encoding="utf-8")
    rejected = call(*args)
    assert rejected.returncode != 0 and json.loads(rejected.stderr)["code"] == "InvalidInput", rejected
    input_file.write_text(json.dumps(envelope), encoding="utf-8")
    saved = call(*args)
    assert saved.returncode == 0, saved.stderr
    result = json.loads(saved.stdout)
    assert result["disposition"] == "created" and int(result["commit"]) == epoch + 1, result
    replay = call(*args)
    assert replay.returncode == 0 and json.loads(replay.stdout) == result, replay
    with OntoBase.open(path, tenant=7) as db:
        assert db.snapshot(valid_at=0).commit == epoch + 1
    print("CLI: byte-identical grammar, invalid extraction refused, create/reopen/replay retained one commit")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--cli", type=Path, required=True)
    args = parser.parse_args()
    dist = distribution("ontobase")
    tags = [line for line in dist.read_text("WHEEL").splitlines() if line.startswith("Tag: ")]
    assert any("-abi3-" in tag for tag in tags), tags
    print(platform.system(), platform.machine(), platform.python_version(), dist.version, ", ".join(tags))
    with args.cli.open("rb") as binary:
        print("CLI SHA-256", hashlib.file_digest(binary, "sha256").hexdigest())
    with TemporaryDirectory() as directory:
        path = Path(directory) / "db"
        epoch, grammar = sync_run(path)
        epoch = asyncio.run(async_run(path, epoch, grammar))
        cli_run(args.cli.resolve(), path, epoch, grammar)
    print("PASS: installed wheel and release CLI extraction contracts")


if __name__ == "__main__":
    main()
