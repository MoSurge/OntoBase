"""Record ordinary v0.2 writer semantics before choosing an RDF member representation.

Run with the system Python. The verified release wheel is installed and run in a
temporary venv outside the checkout. All data belongs to the temporary instance.
"""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def worker(path):
    from importlib.metadata import version
    from ontobase import OntoBase

    assert version("ontobase") == "0.2.0"

    def ident(kind, ordinal):
        return f"{(kind << 56) | (7 << 40) | ordinal:016x}"

    a, b = ident(2, 1), ident(2, 2)
    link, public, restricted = (ident(3, n) for n in (1, 2, 3))
    schema = {
        "format_version": 1, "epoch": 1,
        "tbox": {"classes": {}, "predicates": {
            "1": {"name": "type", "datatype": "node"},
            "2": {"name": "links", "datatype": "node"},
            "3": {"name": "reading", "datatype": "int64"},
        }},
        "rbox": {"functional": [3]}, "abox": {"type_predicate": 1},
        "cbox": {"shapes": []}, "anchors": [], "actions": [],
    }
    edge = {"op": "insert", "subject": a, "predicate": "00000002",
            "fact_id": link, "object": {"node": b}, "valid_start_ns": "0"}
    reading = {"op": "insert", "subject": a, "predicate": "00000003",
               "fact_id": public, "object": {"i64": "1"}, "valid_start_ns": "0"}
    update = dict(reading, fact_id=restricted, policy_tags=["restricted"])
    with OntoBase.open(path, tenant=7) as writer:
        schema_epoch = writer.define_schema(schema)
        first = writer.write([edge, reading], expected_head=schema_epoch)
        second = writer.write([update], expected_head=first)
        third = writer.write([dict(update, op="retract")], expected_head=second)
        assert writer.wait_entailed(third) == third
    observed = []
    with OntoBase.open(path, tenant=7, principal="reader") as reader:
        for epoch in (first, second, third):
            snapshot = reader.snapshot(commit=epoch, valid_at=1)
            row, = snapshot.query("gql", "MATCH (a)-[:links]->(b) RETURN a.reading")["rows"]
            observed.append({"epoch": epoch, "values": row["values"],
                             "witnesses": [w["fact_id"] for w in row["witnesses"]]})
    print(json.dumps({"wheel": version("ontobase"), "after_reopen": observed}), flush=True)
    assert public in observed[0]["witnesses"] and observed[0]["values"] != [None]
    assert all(row["values"] == [None] and row["witnesses"] == [link] for row in observed[1:])


def main():
    root = Path(__file__).resolve().parents[5]
    manifest = json.loads((root / "release/v0.2/manifest.json").read_bytes())
    platform = {"win32": "windows-x86_64", "linux": "linux-x86_64"}[sys.platform]
    entry, = (a for a in manifest["artifacts"] if a["kind"] == "wheel" and a["platform"] == platform)
    wheel = root / "dist/v0.2" / entry["name"]
    with wheel.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    assert digest == entry["sha256"] and wheel.stat().st_size == entry["bytes"]
    print(f"wheel={wheel.name} sha256={digest}", flush=True)
    env = {k: v for k, v in os.environ.items() if k not in {"PYTHONHOME", "PYTHONPATH"}}
    env["PIP_CONFIG_FILE"] = os.devnull
    with tempfile.TemporaryDirectory(prefix="ontobase-s14-legacy-") as tmp:
        work = Path(tmp).resolve()
        assert not work.is_relative_to(root)
        cmd = dict(cwd=work, env=env, check=True)
        subprocess.run([sys.executable, "-m", "venv", "--without-pip", "env"], **cmd)
        py = work / ("env/Scripts/python.exe" if os.name == "nt" else "env/bin/python")
        subprocess.run([sys.executable, "-m", "pip", "--python", py, "--disable-pip-version-check",
                        "install", "--no-index", "--no-deps", "--no-cache-dir", wheel], **cmd)
        subprocess.run([py, "-I", Path(__file__).resolve(), "--worker", work / "db"], **cmd)


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--worker":
        worker(Path(sys.argv[2]))
    else:
        main()
