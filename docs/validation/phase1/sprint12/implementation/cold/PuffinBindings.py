"""Check four different sidecar failures on an isolated generated database."""
import argparse
import json
from pathlib import Path
import subprocess


def replace_footer(raw, change):
    assert raw[:4] == raw[-4:] == b"PFA1" and raw[-8:-4] == bytes(4)
    start = len(raw) - 12 - int.from_bytes(raw[-12:-8], "little")
    assert raw[start-4:start] == b"PFA1"
    doc = json.loads(raw[start:-12])
    assert doc["blobs"]
    for blob in doc["blobs"]:
        change(blob)
    footer = json.dumps(doc, ensure_ascii=False, separators=(",", ":")).encode()
    # Preserve the bitmap data and all blob offsets. Regenerate the standard
    # uncompressed Puffin footer and its length after mutating a single binding.
    return raw[:start] + footer + len(footer).to_bytes(4, "little") + raw[-8:]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--cli", type=Path, required=True)
    p.add_argument("--fixture", type=Path, required=True)
    args = p.parse_args()
    fork = args.fixture
    db = fork / "source"
    assert db.is_dir() and (fork / "reader/alignment.json").is_file()
    epoch = json.loads((fork / "reader/alignment.json").read_bytes())["source"]["epoch"]
    def cli(op, ok):
        cmd = [str(args.cli.resolve()), "--db", str(db), "--principal", "operator", "--namespace", "ns",
               op, "--commit", str(epoch)]
        r = subprocess.run(cmd, capture_output=True)
        assert r.returncode == (0 if ok else 1), (cmd, r.stdout, r.stderr)
        if not ok:
            # Ensure the rejection actually came from reading the damaged file set.
            assert b"lake" in r.stderr.lower(), r.stderr
        print(f"op={op} exit={r.returncode} expected_success={ok}")
        return json.loads(r.stdout) if ok else None
    receipt = cli("export-lake", True)
    standard = db / "lake" / receipt["root"] / "standard"
    index = json.loads((standard / "archive.json").read_bytes())
    other_domain = json.loads((fork / "reader/archive.json").read_bytes())["authorization-domain"]
    assert other_domain != index["authorization-domain"]
    other_uuid = index["tables"][2][-1]["uuid"]
    assert other_uuid != index["tables"][1][-1]["uuid"]
    path = standard / "facts_stated" / "metadata" / (receipt["facts_stated"]+".puffin")
    raw = path.read_bytes()
    cases = [
        ("snapshot", replace_footer(raw, lambda b: b.update({"snapshot-id": b["snapshot-id"]+3}))),
        ("table", replace_footer(raw, lambda b: b["properties"].update({"table-uuid": other_uuid}))),
        ("domain", replace_footer(raw, lambda b: b["properties"].update({"domain": other_domain}))),
        ("footer", raw[:-1] + b"X"),
    ]
    for tag, damaged in cases:
        assert damaged != raw
        try:
            path.write_bytes(damaged)
            cli("inspect-lake", False)
        finally:
            path.write_bytes(raw)
        assert cli("inspect-lake", True) == receipt
        print(f"case={tag} mismatched_reference_rejected=1 restored_receipt_equal=1")
    print("cases=4 rejected=4 original_restorations=4 differences=0")


if __name__ == "__main__":
    main()
