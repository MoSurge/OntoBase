"""Use the original Release benchmark and gates with an already compiled Rust 1.90.0 test executable."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import sys

ROOT = Path(__file__).resolve().parents[6]
sys.dont_write_bytecode = True
sys.path.insert(0, str(ROOT / "benches/sprint10"))
import run as benchmark


def launch(options):
    if not __debug__:
        raise RuntimeError("enable assertions")
    out = options.scratch.resolve()
    assert out.is_relative_to((ROOT / "target/s16-ann").resolve())
    out.mkdir(parents=True, exist_ok=False)
    binary = out / options.exe.name
    shutil.copyfile(options.exe.resolve(), binary)
    def digest(path):
        with path.open("rb") as f:
            return hashlib.file_digest(f, "sha256").hexdigest()
    recorded = digest(binary)
    assert recorded == digest(options.exe)
    base = ROOT / "target/phase1/sprint10"
    slots = [("synthetic", "multi"), ("real", "multi")]
    before = benchmark.input_fingerprints(base, slots)
    benchmark.save(out / "inputs.json", {"sha256": before, "binary_sha256": recorded,
                                        "driver_sha256": digest(Path(benchmark.__file__)),
                                        "rust_sha256": digest(ROOT/"crates/ontobase-segment/tests/sprint10_retrieval.rs")})
    def reuse(package, target, output):
        assert package == "ontobase-segment" and target == ["--test", "sprint10_retrieval"]
        assert digest(binary) == recorded
        return binary
    benchmark.executable = reuse
    os.environ.update(GIT_OPTIONAL_LOCKS="0", RUSTUP_TOOLCHAIN="1.90.0")
    assert not any(k.startswith("ONTOBASE_S10_") for k in os.environ)
    outcomes = {}
    for dataset, model in slots:
        label = dataset + "-" + model
        folder = out/label
        sys.argv = [benchmark.__file__, "--base", str(base), "--output", str(folder),
                    "--profile", "release", "--only", label]
        print("Begin", label, flush=True)
        try:
            benchmark.main()
            outcomes[label] = 0
        except SystemExit as result:
            outcomes[label] = result.code
        benchmark.save(out/"status.json", outcomes)
        print(label, "exit", outcomes[label], flush=True)
    after = benchmark.input_fingerprints(base, slots)
    benchmark.save(out / "after.json", after)
    assert after == before
    if any(outcomes.values()):
        raise SystemExit(1)


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("--exe", type=Path, required=True)
    p.add_argument("--scratch", type=Path, required=True)
    launch(p.parse_args())
