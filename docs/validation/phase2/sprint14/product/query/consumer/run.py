"""Compile the independent public Rust consumer with the reviewed workspace lock."""
import json
import os
from pathlib import Path
import shutil
import subprocess

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[6]
STAGE = ROOT / "target/s14-product/construct-consumer"


def main():
    STAGE.mkdir(parents=True, exist_ok=True)
    paths = ["ontobase-cli-sdk", "ontobase-id", "ontobase-metamodel", "ontobase-traits"]
    deps = [f"{name} = {{ path = {json.dumps((ROOT / 'crates' / name).as_posix())} }}" for name in paths]
    manifest = """[package]
name = "ontobase-s14-construct-consumer"
version = "0.0.0"
edition = "2024"
rust-version = "1.90"
publish = false
[workspace]
resolver = "3"
[[test]]
name = "authority"
path = "authority.rs"
[dev-dependencies]
serde_json = "1"
tempfile = "3"
tokio = { version = "=1.54.1", default-features = false, features = ["rt-multi-thread","time"] }
"""
    (STAGE / "Cargo.toml").write_text(manifest + "\n".join(deps) + "\n", encoding="utf-8")
    shutil.copyfile(ROOT / "Cargo.lock", STAGE / "Cargo.lock")
    shutil.copyfile(HERE / "authority.rs", STAGE / "authority.rs")
    env = dict(os.environ, CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_TEST_DEBUG="0")
    env.setdefault("CARGO_TARGET_DIR", str(ROOT / "target/s14-product/build"))
    cargo = ["cargo", "+1.90.0"]
    subprocess.run(cargo + ["metadata", "--offline", "--format-version", "1"], check=True,
                   env=env, cwd=STAGE, stdout=subprocess.DEVNULL)
    return subprocess.call(cargo + ["test", "--locked", "--offline", "--test", "authority", "--", "--nocapture"],
                           cwd=STAGE, env=env)


if __name__ == "__main__":
    raise SystemExit(main())
