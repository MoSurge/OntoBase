"""Read-only fingerprint of the directory entries preserved during Sprint 15 cleanup."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil


def inspect(directory):
    if not directory.is_dir() or directory.is_symlink() or directory.is_junction():
        raise ValueError(f"Expected a physical directory: {directory}")
    fingerprint = hashlib.sha256()
    files = directories = size = 0
    for parent, dirs, names in os.walk(directory):
        dirs.sort()
        names.sort()
        file_names = set(names)
        directories += len(dirs)
        for name in dirs + names:
            item = Path(parent, name)
            stat = item.lstat()
            record = [item.relative_to(directory).as_posix(), stat.st_mode,
                      stat.st_size, stat.st_mtime_ns]
            fingerprint.update(json.dumps(record, ensure_ascii=True).encode() + b"\n")
            if name in file_names:
                size += stat.st_size
                files += 1
    return {"files": files, "subdirectories": directories, "logical_file_bytes": size,
            "metadata_sha256": fingerprint.hexdigest()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cold-backup", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    paths = ["target/release", *["target/phase1/sprint10/" + s for s in
             ("real", "synthetic", "synthetic-ci", "corpus")], "target/s12-fixtures/table-reader", "dist/v0.2"]
    records = {path: inspect(Path(path)) for path in paths}
    records["external:sprint10"] = inspect(args.cold_backup)
    report = {"protected": records, "free_bytes": shutil.disk_usage(".").free}
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"{len(records)} inventories, {report['free_bytes']} bytes free")


if __name__ == "__main__":
    main()
