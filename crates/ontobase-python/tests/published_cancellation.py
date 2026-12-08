"""Cancel real bundle and RDF imports on either side of their durable publication."""
import argparse
import asyncio
from pathlib import Path
import tempfile
import threading

from ontobase import AsyncOntoBase, OntoBase
from wheel_contract import A, B, LINK, model, row


async def cancel_boundary(db, operation_name, submit, after_publish):
    # Hold the Python/native call boundary just before admission or immediately
    # after durable return. The real worker, token and storage remain in use.
    execute = db._db._execute
    reached = asyncio.Event()
    release = threading.Event()
    loop = asyncio.get_running_loop()
    published = []

    def pause():
        loop.call_soon_threadsafe(reached.set)
        if not release.wait(30):
            raise TimeoutError("test worker did not receive the release signal")

    def gated(operation, *args):
        if operation != operation_name:
            return execute(operation, *args)
        if not after_publish:
            pause()
        receipt = execute(operation, *args)
        published.append(receipt)
        if after_publish:
            pause()
        return receipt

    db._db._execute = gated
    task = asyncio.create_task(submit())
    try:
        await asyncio.wait_for(reached.wait(), 30)
        task.cancel()
        # The task's cancelled shield wakes first on this event loop,
        # delivering cancellation to the real native token before release.
        loop.call_soon(release.set)
        if after_publish:
            receipt = await asyncio.wait_for(task, 30)
            assert published == [receipt]
            return receipt
        try:
            await asyncio.wait_for(task, 30)
        except asyncio.CancelledError:
            pass
        else:
            raise AssertionError("import admitted a cancelled request")
        assert not published
    finally:
        release.set()
        db._db._execute = execute


async def verify(directory, bundle, source_head, root, *, after_publish):
    async with AsyncOntoBase.open(directory) as db:
        target = await db.snapshot(commit=0)
        receipt = await cancel_boundary(db, "import_bundle", lambda: target.import_bundle(bundle, key="restore"), after_publish)
        if after_publish:
            assert receipt["root"] == root
    with OntoBase.open(directory) as reopened:
        assert reopened.snapshot().commit == (source_head if after_publish else 0)
        if after_publish:
            assert reopened.snapshot(commit=0).import_bundle(bundle, key="restore") == receipt


async def verify_rdf(directory, after_publish):
    with OntoBase.open(directory) as db:
        schema = model("00" * 32)
        schema["actions"] = []
        schema["tbox"]["predicates"][str(int(LINK, 16))]["name"] = "urn:link"
        epoch = db.define_schema(schema)
    document = b"<urn:a> <urn:link> <urn:b> ."
    async with AsyncOntoBase.open(directory) as db:
        target = await db.snapshot(commit=epoch)
        receipt = await cancel_boundary(db, "import_rdf", lambda: target.import_rdf(document, format="nt", key="cancel"), after_publish)
    with OntoBase.open(directory) as db:
        current = db.snapshot()
        assert current.commit == epoch + int(after_publish)
        assert current.sparql("ASK { <urn:a> <urn:link> <urn:b> }")["value"] is after_publish
        if after_publish:
            assert db.snapshot(commit=epoch).import_rdf(document, format="nt", key="cancel") == receipt


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--rdf", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        base = Path(temp)
        bundle = base / "bundle"
        with OntoBase.open(base / "source") as db:
            schema = model("00" * 32)
            schema["actions"] = []
            epoch = db.define_schema(schema)
            head = db.write([row(1, A, LINK, {"node": B})], expected_head=epoch)
            db.wait_entailed(head)
            root = db.snapshot(commit=head).export_bundle(bundle)["root"]
        for after in (False, True):
            asyncio.run(verify(base / str(int(after)), bundle, head, root, after_publish=after))
            if args.rdf:
                asyncio.run(verify_rdf(base / f"rdf-{int(after)}", after))
    if args.rdf:
        print("rdf_cancel_before_publish=0_commits rdf_cancel_after_publish=original_receipt "
              "reopened_receipt_replays=1 boundaries_passed=2/2")
    print("bundle_cancel_before_publish=0_commits bundle_cancel_after_publish=original_receipt "
          "reopened_receipt_replays=1 boundaries_passed=2/2")


if __name__ == "__main__":
    main()
