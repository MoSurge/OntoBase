"""Verify the Git revision and bytes of the eleven packaged consumers."""
import argparse
import hashlib
import json
from pathlib import Path
import tarfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("packages", type=Path, help="Cargo target/package directory")
    parser.add_argument("evidence", type=Path, help="release/package_check.py output")
    parser.add_argument("revision", help="Full signed checkout commit ID")
    args = parser.parse_args()
    results = json.loads((args.evidence / "results.json").read_text(encoding="utf-8"))
    if len(results["archives"]) != 11 or results["unpacked_all_targets_exit"] != 0:
        raise ValueError("incomplete all-targets archive results")
    revisions = {}
    for row in results["archives"]:
        path = args.packages / row["file"]
        with path.open("rb") as src:
            if hashlib.file_digest(src, "sha256").hexdigest() != row["sha256"]:
                raise ValueError(f"archive checksum mismatch for {path.name}")
        with tarfile.open(path) as tar:
            member = tar.extractfile(f"{path.stem}/.cargo_vcs_info.json")
            vcs = json.load(member)
        if vcs["git"]["sha1"] != args.revision or vcs["git"].get("dirty", False):
            raise ValueError(f"unexpected checkout for {path.name}: {vcs}")
        revisions[row["name"]] = vcs["git"]["sha1"]
    report = {"archives": revisions, "checked": len(revisions), "exit_code": 0}
    (args.evidence / "revisions.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"{len(revisions)}/11 archives match {args.revision} and the recorded SHA-256")


if __name__ == "__main__":
    main()
