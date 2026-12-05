"""Exercise both cancellation boundaries of a real durable bundle import."""
import asyncio
from pathlib import Path
import tempfile
import threading

from ontobase import AsyncOntoBase, OntoBase
from wheel_contract import A, B, LINK, model, row


async def verify(directory, bundle, source_head, root, *, after_publish):
    # Hold the Python/native call boundary just before admission or immediately
    # after durable return. The real worker, token and storage remain in use.
    async with AsyncOntoBase.open(directory) as db:
        target = await db.snapshot(commit=0)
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
            if operation != "import_bundle":
                return execute(operation, *args)
            if not after_publish:
                pause()
            receipt = execute(operation, *args)
            published.append(receipt)
            if after_publish:
                pause()
            return receipt

        db._db._execute = gated
        task = asyncio.create_task(target.import_bundle(bundle, key="restore"))
        try:
            await asyncio.wait_for(reached.wait(), 30)
            task.cancel()
            # The task's cancelled shield wakes first on this event loop,
            # delivering cancellation to the real native token before release.
            loop.call_soon(release.set)
            if after_publish:
                receipt = await asyncio.wait_for(task, 30)
                assert published == [receipt] and receipt["root"] == root
            else:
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
    with OntoBase.open(directory) as reopened:
        assert reopened.snapshot().commit == (source_head if after_publish else 0)
        if after_publish:
            assert reopened.snapshot(commit=0).import_bundle(bundle, key="restore") == receipt


def main():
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
    print("bundle_cancel_before_publish=0_commits bundle_cancel_after_publish=original_receipt "
          "reopened_receipt_replays=1 boundaries_passed=2/2")


if __name__ == "__main__":
    main()
