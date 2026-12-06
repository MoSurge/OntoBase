"""Compare the locked target feature graphs to the Sprint 14 merge base."""

import argparse
import gzip
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import tomllib
import zipfile


BASE = "8dc0cbf567568b59427e2073b794df9aa98e91a2"
TARGETS = ("x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu")


def graph(root, target):
    command = ["cargo", "+1.90.0", "tree", "--locked", "--offline", "--workspace",
               "--color", "never", "--target", target, "-e", "features"]
    data = subprocess.check_output(command, cwd=root).decode("utf-8")
    data = data.replace(str(root), "<workspace>").replace(root.as_posix(), "<workspace>")
    return data.replace("\r\n", "\n").encode("utf-8")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path, required=True)
    output = p.parse_args().output
    output.mkdir(parents=True, exist_ok=True)
    root = Path(subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).strip())
    lock = (root / "Cargo.lock").read_bytes()
    packages = tomllib.loads(lock.decode())["package"]
    result = {"baseline": BASE, "candidate_parent": subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=root, text=True).strip(),
        "tool": subprocess.check_output(["cargo", "+1.90.0", "--version"], text=True).strip(),
        "registry_packages": sum(p.get("source", "").startswith("registry+") for p in packages),
        "targets": {}}
    with tempfile.TemporaryDirectory(prefix="ontobase-s14-features-") as tmp:
        baseline = Path(tmp).resolve()
        archive = baseline / "source.zip"
        subprocess.run(["git", "archive", "--format=zip", "-o", archive, BASE, "Cargo.toml",
                        "Cargo.lock", "deny.toml", "crates"], cwd=root, check=True)
        with zipfile.ZipFile(archive) as z:
            z.extractall(baseline)
        for name in ("Cargo.lock", "deny.toml"):
            old = (baseline / name).read_bytes().replace(b"\r\n", b"\n")
            current = (root / name).read_bytes().replace(b"\r\n", b"\n")
            result[name + "_unchanged"] = old == current
        for target in TARGETS:
            old, current = graph(baseline, target), graph(root, target)
            hashes = {}
            for side, data in (("baseline", old), ("candidate", current)):
                hashes[side] = hashlib.sha256(data).hexdigest()
                if side == "baseline" or current != old:
                    (output / f"{target}.{side}.txt.gz").write_bytes(gzip.compress(data, mtime=0))
            result["targets"][target] = dict(sha256=hashes, equal=current == old,
                                             lines=len(current.splitlines()))
    print(json.dumps(result, indent=2))
    assert result["registry_packages"] == 421 and result["deny.toml_unchanged"]
    assert result["Cargo.lock_unchanged"] and all(t["equal"] for t in result["targets"].values())


if __name__ == "__main__":
    main()
