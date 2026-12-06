"""Compile and execute the exact v0.2 downstream consumers against two library trees."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]
REV = "74bec2106c424a88a1480461eda89e91329d3431"


def extract(work):
    dest = work / "frozen-74bec21"
    src = ROOT / ".git"
    if not src.exists():
        raise ValueError("run from an OntoBase checkout with the v0.2 tag")
    dest.mkdir()
    with tempfile.TemporaryFile() as archive:
        subprocess.run(["git", "-C", ROOT, "archive", "--format=tar", REV, "Cargo.toml",
                        "Cargo.lock", "crates", "quickstart", "LICENSE", "README.md"],
                       check=True, stdout=archive)
        archive.seek(0)
        with tarfile.open(fileobj=archive) as tar:
            tar.extractall(dest, filter="data")
    return dest


def run(args, output):
    print("$", " ".join(map(str, args)), flush=True)
    with output.open("w", encoding="utf-8") as sink:
        proc = subprocess.Popen(args, cwd=output.parent, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, text=True, errors="replace")
        for line in proc.stdout:
            print(line, end="", file=sink, flush=True)
            if "test result:" in line or " error" in line or line.startswith("error"):
                print(line, end="", flush=True)
        status = proc.wait()
        print(f"exit_code={status}", file=sink)
    if status:
        raise subprocess.CalledProcessError(status, args)


def manifest(lib):
    deps = ["ontobase-id", "ontobase-traits", "ontobase-runtime", "ontobase-kbox",
            "ontobase-metamodel", "ontobase-query", "ontobase-reasoner", "ontobase-segment",
            "ontobase-storage-local", "ontobase-memory"]
    return """[package]
name="frozen-consumer"
version="0.1.0"
edition="2024"
rust-version="1.90"
[workspace]
resolver="3"
[dependencies]
futures-util={version="0.3",default-features=false,features=["std"]}
futures-executor="0.3"
fjall={version="=3.1.13",default-features=false}
tempfile="3"
blake3="1"
tokio={version="1",default-features=false,features=["rt","macros","time"]}
serde_json="1"
""" + "".join(f'{d}={{path={json.dumps(str(lib / "crates" / d))}}}\n' for d in deps)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work", type=Path, required=True, help="fresh directory")
    parser.add_argument("--logs", type=Path, required=True)
    parser.add_argument("--target-dir", type=Path, required=True)
    args = parser.parse_args()
    work, logs = args.work.resolve(), args.logs.resolve()
    work.mkdir(parents=True, exist_ok=False)
    logs.mkdir(parents=True, exist_ok=True)
    os.environ.update(CARGO_TARGET_DIR=str(args.target_dir.resolve()), CARGO_INCREMENTAL="0",
                      CARGO_PROFILE_TEST_DEBUG="0", CARGO_PROFILE_DEV_DEBUG="0")
    tag = subprocess.check_output(["git", "-C", ROOT, "rev-parse", "v0.2.0^{commit}"], text=True).strip()
    assert tag == REV
    old = extract(work)
    harness = work / "consumer" / "crates" / "runtime"
    tests = harness / "tests"
    frozen = old / "crates" / "ontobase-runtime" / "tests"
    tests.mkdir(parents=True)
    for name in ("composition.rs", "week14.rs"):
        shutil.copyfile(frozen / name, tests / name)
    for directory in ("week14", "chk08", "memory_tiers"):
        shutil.copytree(frozen / directory, tests / directory)
    shutil.copytree(old / "crates/ontobase-kbox/tests/fixtures", harness.parent / "ontobase-kbox/tests/fixtures")
    fingerprints = {p.relative_to(tests).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
                    for p in sorted(tests.rglob("*")) if p.is_file()}
    (logs / "frozen-files.json").write_text(json.dumps({"git": tag, "sha256": fingerprints}, indent=2) + "\n")
    for name, lib in (("old-old", old), ("old-candidate", ROOT)):
        (harness / "Cargo.toml").write_text(manifest(lib), encoding="utf-8")
        shutil.copyfile(lib / "Cargo.lock", harness / "Cargo.lock")
        # Cargo updates only the disposable host's name and dependencies.
        cmd = ["cargo", "+1.90.0", "test", "--offline", "--manifest-path", harness / "Cargo.toml"]
        run(cmd, logs / f"{name}.txt")
        for file, sha in fingerprints.items():
            assert hashlib.sha256((tests / file).read_bytes()).hexdigest() == sha
    # The immutable old fixture stays a standalone integration test. For optional
    # capability probes, compile its byte-exact prefix plus a separate child test
    # module, giving that module ordinary Rust access to its private test doubles.
    ext = tests / "rdf_defaults.rs"
    prefix = (tests / "composition.rs").read_bytes()
    ext.write_bytes(prefix + b'\n#[path="new_defaults.inc"] mod rdf_defaults;\n')
    shutil.copyfile(HERE / "new_defaults.rs", tests / "new_defaults.inc")
    run([*cmd, "--test", "rdf_defaults", "rdf_defaults::", "--", "--nocapture"],
        logs / "default-unsupported.txt")
    print(f"U7 frozen_files={len(fingerprints)} old_old=0 old_candidate=0 new_capabilities=0", flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("assertions must be enabled")
    main()
