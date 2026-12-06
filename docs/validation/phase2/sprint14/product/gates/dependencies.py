"""Compare the actual target-specific Cargo graphs against the Sprint 13 merge."""
import difflib
import hashlib
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import tomllib

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]
BASE = "8dc0cbf567568b59427e2073b794df9aa98e91a2"
TARGETS = ("x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu")


def packages(checkout):
    lock = tomllib.loads((checkout / "Cargo.lock").read_text(encoding="utf-8"))
    return sorted((p["name"], p["version"], p["checksum"]) for p in lock["package"]
                  if p.get("source", "").startswith("registry+"))


def features(checkout, target):
    command = ["cargo", "+1.90.0", "tree", "--offline", "--locked", "--workspace",
               "--target", target, "-e", "features", "--charset", "ascii"]
    raw = subprocess.check_output(command, cwd=checkout, encoding="utf-8")
    return raw.replace(str(checkout), "<checkout>").replace(checkout.as_posix(), "<checkout>")


def digest(data):
    return hashlib.sha256(data).hexdigest()


def main():
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        with tempfile.TemporaryFile() as archive:
            subprocess.run(["git", "archive", BASE, "crates", "Cargo.toml", "Cargo.lock",
                            "deny.toml", "README.md", "LICENSE"], cwd=ROOT, stdout=archive, check=True)
            archive.seek(0)
            with tarfile.open(fileobj=archive) as tar:
                tar.extractall(base, filter="data")
        old, new = packages(base), packages(ROOT)
        assert old == new and len(new) == 421
        policy = (ROOT / "deny.toml").read_bytes().replace(b"\r\n", b"\n")
        assert policy == (base / "deny.toml").read_bytes().replace(b"\r\n", b"\n")
        result = {"baseline": BASE, "registry_packages": len(new), "registry_delta": 0,
                  "deny_toml_sha256_lf": digest(policy), "targets": {}}
        for target in TARGETS:
            before, after = features(base, target), features(ROOT, target)
            delta = list(difflib.unified_diff(before.splitlines(True), after.splitlines(True),
                                              "baseline", "candidate", n=2))
            (HERE / f"features-{target}.diff").write_text("".join(delta), encoding="utf-8", newline="\n")
            result["targets"][target] = {"before_sha256": digest(before.encode()),
                                         "after_sha256": digest(after.encode()), "diff_lines": len(delta)}
        (HERE / "dependencies.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
