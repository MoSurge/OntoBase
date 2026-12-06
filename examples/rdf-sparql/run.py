"""Use an installed candidate wheel; optionally compare a compiled CLI."""
import argparse
import asyncio
import json
from pathlib import Path
import subprocess
import tempfile

from ontobase import AsyncOntoBase, OntoBase, OntoBaseError

DATA = b'@prefix m: <urn:example:> . m:s m:count 01, 1 .'
ASK = "ASK { <urn:example:s> <urn:example:count> ?x }"
SELECT = "SELECT ?v WHERE { <urn:example:s> <urn:example:count> ?v } ORDER BY ?v"
MODEL = {"format_version": 1, "epoch": 1,
         "tbox": {"classes": {}, "predicates": {"1": {"name": "urn:example:type", "datatype": "node"},
                                                "2": {"name": "urn:example:count", "datatype": "int64"}}},
         "rbox": {}, "cbox": {"shapes": []}, "abox": {"type_predicate": 1}, "anchors": [], "actions": []}


def prepare(path):
    with OntoBase.open(path) as db:
        db.define_schema(MODEL)
        old = db.snapshot()
        first = old.import_rdf(DATA, format="turtle", key="original")
        assert old.import_rdf(DATA, format="turtle", key="original") == first
        epoch = int(first["commit"])
        db.wait_entailed(epoch)
        assert old.sparql(ASK)["value"] is False
        pinned = db.snapshot(commit=epoch)
        result = pinned.sparql(SELECT)
        assert pinned.sparql(SELECT, consistency_view="authorized_domain") == result
        forms = {row["bindings"]["v"]["literal"]["lexical"] for row in result["rows"]}
        assert forms == {"01", "1"}, forms
        for fmt in ("nt", "turtle", "jsonld"):
            assert pinned.export_rdf(format=fmt)["document"]
        return epoch, result, pinned.export_rdf(format="nt")["document"]


async def async_check(path, epoch, expected):
    async with AsyncOntoBase.open(path) as db:
        snapshot = await db.snapshot(commit=epoch)
        assert await snapshot.sparql(SELECT) == expected
        out = await snapshot.export_rdf(format="jsonld")
        assert out == await snapshot.export_rdf(format="jsonld", consistency_view="authorized_domain")
        assert json.loads(out["document"])
        try:
            await snapshot.import_rdf(b"broken", format="nt", key="invalid")
        except OntoBaseError as e:
            assert e.code == "SyntaxError" and e.details["span"]["line"] == 1, e.details
        else:
            raise AssertionError("invalid import succeeded")
        assert (await db.snapshot()).commit == epoch


def main():
    parser = argparse.ArgumentParser(__doc__)
    parser.add_argument("--cli", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as d:
        work = Path(d)
        path = work / "db"
        epoch, result, nt = prepare(path)
        asyncio.run(async_check(path, epoch, result))
        with OntoBase.open(path, principal="reader", namespace="other") as low:
            assert low.snapshot(commit=epoch).sparql(ASK)["value"] is False
        if args.cli:
            cmd = [str(args.cli.resolve()), "--db", str(path)]
            query = subprocess.check_output([*cmd, "sparql", "--commit", str(epoch), SELECT], encoding="utf8")
            assert json.loads(query) == result
            dst = work / "data.nt"
            subprocess.run([*cmd, "export-rdf", "--commit", str(epoch), "--format", "nt", str(dst)], check=True)
            assert dst.read_text(encoding="utf8") == nt
            copy = work / "restore"
            with OntoBase.open(copy) as db:
                db.define_schema(MODEL)
                source = db.snapshot().commit
            receipt = subprocess.check_output([str(args.cli.resolve()), "--db", str(copy), "import-rdf", "--commit", str(source), "--format", "nt", "--key", "restore", str(dst)])
            with OntoBase.open(copy) as db:
                commit = int(json.loads(receipt)["commit"])
                db.wait_entailed(commit)
                assert db.snapshot(commit=commit).sparql(ASK)["value"] is True
    print("RDF lexical variants=2 formats=3, old/new snapshots, sync/async and two authorization domains passed")


if __name__ == "__main__":
    main()
