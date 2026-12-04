"""Independently check ordered-f64 ground truth on every frozen Sprint 10 panel."""
import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--threads", type=int, default=8)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    manifest = {"inputs": {}, "ordered_f64": {}, "top10_tsv": {}}
    src = Path(__file__).with_name("ordered_oracle.rs")
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory)
        exe = work / ("ordered_oracle.exe" if os.name == "nt" else "ordered_oracle")
        subprocess.run(
            ["rustc", "+1.90.0", "--edition", "2024", "-O", "-C", "target-cpu=native",
             "-D", "warnings", src, "-o", exe], check=True)
        for dataset, mode in [("synthetic", "multi"), ("real", "multi"), ("real", "mrl")]:
            panel = f"{dataset}-{mode}"
            stem = "ordered-oracle-" + panel
            data = args.base / dataset
            result = work / (stem + ".f64")
            cmd = [exe, data, mode, str(args.threads), result]
            audit = subprocess.run(cmd, capture_output=True, text=True)
            (args.output / (stem + ".txt")).write_text(audit.stdout + audit.stderr, encoding="utf-8")
            print(audit.stdout, end="", flush=True)
            audit.check_returncode()
            manifest["ordered_f64"][panel] = sha(result)
            tsv = result.with_suffix(".tsv")
            manifest["top10_tsv"][panel] = sha(tsv)
            with tsv.open("rb") as rows, (args.output / (stem + ".tsv.gz")).open("wb") as dest:
                with gzip.GzipFile(filename="", mode="wb", mtime=0, fileobj=dest) as out:
                    shutil.copyfileobj(rows, out)
            for name in ("masks.u32", f"{mode}-truth.f64", f"{mode}-doc.f32", f"{mode}-doc.idx",
                         f"{mode}-query.f32", f"{mode}-query.idx"):
                key = f"{dataset}/{name}"
                if key not in manifest["inputs"]:
                    manifest["inputs"][key] = sha(data / name)
    (args.output / "ordered-oracle-sha256.json").write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
