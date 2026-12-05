"""Run against a native SDK and CLI built from the same checkout."""
import argparse
import asyncio
import json
import shutil
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

from ontobase import AsyncOntoBase, OntoBase, OntoBaseError
from wheel_contract import A, B, LINK, model, row


def cli(binary, db, *args):
    return json.loads(subprocess.check_output([binary, "--db", db, *args], text=True))


async def verify(program, base):
    source, target = base / "source", base / "target"
    archive, export = base / "bundle", base / "cli-bundle"
    schema = model("00" * 32)
    schema["actions"] = []
    with OntoBase.open(source) as db:
        e = db.define_schema(schema)
        e = db.write([row(1, A, LINK, {"node": B})], expected_head=e)
        db.wait_entailed(e)
        snap = db.snapshot(commit=e)
        published = snap.export_lake()
        assert snap.inspect_lake() == published
        delivered = snap.lake_files(base / "python-lake")
        assert delivered["root"] == published["root"] and delivered["files"] >= 3
        try:
            db.snapshot(commit=e, valid_at=0).export_bundle(base / "point-snapshot")
        except OntoBaseError as error:
            assert error.code == "InvalidInput"
        else:
            raise AssertionError("point snapshot widened into a branch backup")
        receipt = snap.export_bundle(archive)
        query = "MATCH (a)-[:links*1..2]->(b) WHERE a=$x RETURN b"
        expected = snap.query("gql", query, {"x": A})
        assert expected["rows"][0]["values"] == [B]
    assert cli(program, source, "inspect-lake", "--commit", str(e)) == published
    query_file = base / "ground.json"
    query_file.write_text(json.dumps({"text": "absent"}), encoding="utf8")
    grounded = cli(program, source, "ground", "--commit", str(e), "--valid-at-ns", "5", query_file)
    assert "hits" in grounded and "context_id" not in grounded
    cli_lake = cli(program, source, "lake-files", "--commit", str(e), base / "cli-lake")
    assert (cli_lake["root"], cli_lake["files"]) == (published["root"], delivered["files"])
    assert cli(program, source, "export-bundle", "--commit", str(e), export) == receipt
    shutil.rmtree(source)
    async with AsyncOntoBase.open(target) as db:
        restored = await (await db.snapshot()).import_bundle(archive, key="python-restore")
        assert restored["root"] == receipt["root"]
        snapshot = await db.snapshot(commit=e)
        assert await snapshot.query("gql", query, {"x": A}) == expected
        assert await snapshot.inspect_lake() == published
    with OntoBase.open(target, principal="reader") as db:
        try:
            db.snapshot().export_bundle(base / "denied")
        except OntoBaseError as error:
            assert error.code == "PermissionDenied"
        else:
            raise AssertionError("missing raw-archive authorization")
        assert not (base / "denied").exists()
    final = base / "cli-target"
    assert cli(program, final, "import-bundle", "--commit", "0", "--key", "cli-restore", export)["root"] == receipt["root"]
    assert cli(program, final, "import-bundle", "--commit", "0", "--key", "cli-restore", export)["root"] == receipt["root"]
    assert cli(program, final, "query", "--dialect", "gql", "--params", json.dumps({"x": A}), query) == expected
    print(f"published_tables=3 authorized_cli_python_receipts=2 restored_instances=2 "
          f"source_removed=1 denied_exports=2 lake_deliveries=2 files_per_delivery={delivered['files']} "
          f"query_rows={len(expected['rows'])} differences=0")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", required=True, type=Path)
    args = parser.parse_args()
    with TemporaryDirectory() as directory:
        asyncio.run(verify(args.cli.resolve(), Path(directory)))
