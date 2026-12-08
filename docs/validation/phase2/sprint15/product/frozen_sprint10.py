"""Record the complete Sprint 10 input tree, including root-level files and directories."""

import argparse
import hashlib
import json
from pathlib import Path


def inventory(root):
    entries = {}
    for path in (root, *sorted(root.rglob("*"))):
        if path.is_symlink() or (hasattr(path, "is_junction") and path.is_junction()):
            raise ValueError(f"unexpected linked input: {path}")
        stat = path.stat()
        record = {"type": "directory" if path.is_dir() else "file", "mtime_ns": stat.st_mtime_ns}
        if not path.is_dir():
            if not path.is_file():
                raise ValueError(f"unexpected input type: {path}")
            with path.open("rb") as file:
                record.update(bytes=stat.st_size, sha256=hashlib.file_digest(file, "sha256").hexdigest())
        entries[path.relative_to(root).as_posix()] = record
    return entries


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--compare", type=Path)
    args = parser.parse_args()
    if args.output.resolve().is_relative_to(args.root.resolve()):
        parser.error("write the manifest outside the frozen input tree")
    actual = inventory(args.root)
    with args.output.open("x", encoding="utf-8", newline="\n") as out:
        json.dump(actual, out, indent=2, sort_keys=True)
        out.write("\n")
    if args.compare and actual != json.loads(args.compare.read_text(encoding="utf-8")):
        raise SystemExit("frozen entries differ")
    print(f"entries={len(actual)} files={sum(item['type'] == 'file' for item in actual.values())}")
