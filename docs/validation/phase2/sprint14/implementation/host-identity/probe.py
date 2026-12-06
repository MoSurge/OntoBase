"""Run the native-source membership control against a clean local Git tree."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import zipfile


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--revision", default="ad4d572")
    args = p.parse_args()
    root = Path(subprocess.check_output(
        ["git", "rev-parse", "--show-toplevel"], text=True
    ).strip())
    scratch = root / "target" / "s14-host-identity"
    scratch.mkdir(parents=True, exist_ok=True)
    revision = subprocess.check_output(
        ["git", "rev-parse", "--verify", f"{args.revision}^{{commit}}"], text=True
    ).strip()
    print("source", revision, flush=True)
    with tempfile.TemporaryDirectory(dir=scratch) as tmp:
        dest = Path(tmp)
        archive = dest / "source.zip"
        with archive.open("wb") as output:
            subprocess.run(
                ["git", "archive", "--format=zip", revision, "Cargo.toml", "Cargo.lock",
                 "crates", "docs", "quickstart", "LICENSE", "README.md"],
                stdout=output, check=True, cwd=root,
            )
        source = dest / "source"
        with zipfile.ZipFile(archive) as src:
            src.extractall(source)
        shutil.copyfile(
            Path(__file__).with_name("source_members.rs"),
            source / "crates/ontobase-reasoner/tests/s14_source_members.rs",
        )
        env = os.environ.copy()
        env.update({
            "CARGO_TARGET_DIR": str(scratch / "artifacts"),
            "CARGO_PROFILE_DEV_DEBUG": "0", "CARGO_PROFILE_TEST_DEBUG": "0",
            "CARGO_INCREMENTAL": "0", "CARGO_TERM_COLOR": "never",
        })
        command = ["cargo", "+1.90.0", "test", "--offline", "--locked", "-p",
                   "ontobase-reasoner", "--test", "s14_source_members", "--", "--nocapture"]
        print("command", *command, flush=True)
        exit_code = subprocess.run(command, cwd=source, env=env).returncode
        print("cargo exit", exit_code, flush=True)
        return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
