"""Recompile the released v0.2 plugin consumers against the Sprint 15 baseline."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile
import tomllib


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]
S14 = ROOT / "docs/validation/phase2/sprint14/product/upgrade"
REV = "74bec2106c424a88a1480461eda89e91329d3431"


def blob(rev, path):
    return subprocess.check_output(["git", "show", f"{rev}:{path}"], cwd=ROOT)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--target-dir", type=Path, default=ROOT/"target/s15-workspace/msrv")
    p.add_argument("--log", type=Path, default=HERE/"frozen.log",
                   help="Keep candidate reruns separate from the reviewed preflight log")
    p.add_argument("--released", action="store_true", help="Use the libraries at the frozen v0.2.0 tag as a positive control")
    args = p.parse_args()
    # Raw Git blobs use LF. The recorded Linux digest is for those exact bytes;
    # the Sprint 14 Windows git-archive files used checkout CRLF conversion.
    model = json.loads((S14.parent/"linux/final/upgrade/u7/frozen-files.json").read_text(encoding="utf-8"))
    assert model["git"] == REV
    assert subprocess.check_output(["git","rev-parse","v0.2.0^{commit}"], cwd=ROOT, text=True).strip() == REV
    head = subprocess.check_output(["git","rev-parse","HEAD"], cwd=ROOT, text=True).strip()
    scratch = ROOT/"target/s15-contracts"
    scratch.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, CARGO_TARGET_DIR=str(args.target_dir.resolve()), CARGO_INCREMENTAL="0",
               CARGO_BUILD_JOBS="4", CARGO_PROFILE_TEST_DEBUG="0", CARGO_PROFILE_DEV_DEBUG="0",
               CARGO_TERM_COLOR="never")
    command = ["cargo","+1.90.0","test","--offline","--no-fail-fast","--tests","--","--nocapture"]
    with tempfile.TemporaryDirectory(dir=scratch) as path:
        root = Path(path)
        harness = root/"crates"/"runtime"
        tests = harness/"tests"
        for name, checksum in model["sha256"].items():
            b = blob(REV, "crates/ontobase-runtime/tests/" + name)
            if hashlib.sha256(b).hexdigest() != checksum:
                raise ValueError(name)
            target = tests/name
            target.parent.mkdir(exist_ok=True, parents=True)
            target.write_bytes(b)
        fixtures = "crates/ontobase-kbox/tests/fixtures"
        for name in subprocess.check_output(["git","ls-tree","-r","--name-only",REV,fixtures],
                                             cwd=ROOT,text=True).splitlines():
            target = root/name
            target.parent.mkdir(exist_ok=True, parents=True)
            target.write_bytes(blob(REV,name))
        driver = runpy.run_path(S14/"consumer.py")
        libraries = driver["extract"](root) if args.released else ROOT
        locked = libraries/"Cargo.lock"
        (harness/"Cargo.toml").write_text(driver["manifest"](libraries),encoding="utf-8")
        shutil.copyfile(locked, harness/"Cargo.lock")
        built = (tests/"composition.rs").read_bytes() + (
            b'\n#[path="defaults.inc"] mod rdf_defaults;\n#[path="operations.inc"] mod rdf_operations;\n'
        )
        if not args.released:
            (tests/"sprint15_rdf_negotiation.rs").write_bytes(built)
            shutil.copyfile(S14/"new_defaults.rs",tests/"defaults.inc")
            shutil.copyfile(HERE/"builder.rs",tests/"builder.rs")
            shutil.copyfile(HERE/"rdf_operations.rs",tests/"operations.inc")
        report = subprocess.run(command, cwd=harness, env=env, text=True, encoding="utf-8", errors="replace",
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        digest = lambda f: { (pkg["name"],pkg["version"]):pkg["checksum"]
                            for pkg in tomllib.loads(f.read_text(encoding="utf-8"))["package"] if "source" in pkg }
        actual, original = digest(harness/"Cargo.lock"), digest(locked)
        assert all(original.get(k) == v for k,v in actual.items())
        raw = (f"revision={head}\nlibraries={REV if args.released else head}\nfrozen={REV}\nunchanged_test_files={len(model['sha256'])}\n"
               f"registry_matches_product_lock={len(actual)}\n$ {' '.join(command)}\n"
               + report.stdout + f"\nexit_code={report.returncode}\n")
        args.log.parent.mkdir(parents=True, exist_ok=True)
        args.log.write_text(raw.replace(str(ROOT),"<repo>"),encoding="utf-8",newline="\n")
        report.check_returncode()
        for name, checksum in model["sha256"].items():
            assert hashlib.sha256((tests/name).read_bytes()).hexdigest() == checksum
        if args.released:
            assert "6 passed; 0 failed" in raw and "15 passed; 0 failed; 2 ignored" in raw
            print("frozen v0.2 libraries: 6 composition + 15 interchangeable stack passed, 2 marked ignored")
            return
        for expected in ["builder_required_named_fields=6 builder_and_instance_Send_Sync=2",
                         "6 passed; 0 failed", "15 passed; 0 failed; 2 ignored",
                         "9 passed; 0 failed", "legacy_write_dispatches=0 actions=0",
                         "explicit_authorized_domain_rdf=Unsupported catalog_dispatches=0"]:
            assert expected in raw, expected
        assert raw.count("default_RDF operation=") == 11
        print("frozen v0.2 tests: 6 composition + 15 interchangeable stack passed, 2 marked ignored")
        print("negotiation: 2 previous default tests and 11 exact RDF operation denials passed; 6 duplicate composition tests")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Remove -O to enable assertions")
    main()
