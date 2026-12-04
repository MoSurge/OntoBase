"""Create an independent directory containing only the first 32 frozen queries."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import tempfile

QUERIES = 32


def copy_prefix(source, target, length):
    checksum = hashlib.sha256()
    remaining = length
    with source.open("rb", buffering=0) as reader, target.open("xb") as writer:
        while remaining:
            data = reader.read(min(1024 * 1024, remaining))
            if not data:
                raise ValueError(f"short {source.name}: expected {length} bytes")
            writer.write(data)
            checksum.update(data)
            remaining -= len(data)
    return {"bytes": length, "sha256": checksum.hexdigest()}


def materialize(source, destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.exists():
        raise FileExistsError(destination)
    manifest = {"queries": QUERIES, "first_query": 0, "last_query": 31, "corpora": {}}
    with tempfile.TemporaryDirectory(dir=destination.parent) as temporary:
        staging = Path(temporary) / "calibration"
        staging.mkdir()
        for name, documents in [("real", 10_000), ("synthetic", 20_000)]:
            src, dest = source / name, staging / name
            dest.mkdir()
            files = {}
            slots = (
                [("multi", 128), ("mrl", 768)] if name == "real" else [("multi", 128)]
            )
            for slot, dim in slots:
                for ext in ["idx", "f32"]:
                    file = f"{slot}-doc.{ext}"
                    shutil.copyfile(src / file, dest / file)
                query_idx = f"{slot}-query.idx"
                files[query_idx] = copy_prefix(
                    src / query_idx, dest / query_idx, 8 * (QUERIES + 1)
                )
                offsets = struct.unpack(
                    f"<{QUERIES + 1}Q", (dest / query_idx).read_bytes()
                )
                if offsets[0] != 0 or any(a >= b for a, b in zip(offsets, offsets[1:])):
                    raise ValueError(f"invalid {name}/{query_idx}")
                for file, size in [
                    (f"{slot}-query.f32", 4 * dim * offsets[-1]),
                    (f"{slot}-truth.f64", 8 * documents * QUERIES),
                ]:
                    files[file] = copy_prefix(src / file, dest / file, size)
            mask = "masks.u32"
            files[mask] = copy_prefix(src / mask, dest / mask, 4 * documents * QUERIES)
            manifest["corpora"][name] = {
                "documents": documents,
                "calibration_files": files,
            }
        (staging / "calibration.json").write_text(
            json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
        )
        os.rename(staging, destination)
    return manifest


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    print(json.dumps(materialize(args.source, args.output), indent=2))
