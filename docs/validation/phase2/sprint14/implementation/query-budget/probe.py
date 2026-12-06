"""Exercise the authorized QuerySession on one-row and 129-row public corpora."""
from pathlib import Path
import os
import shutil
import subprocess
import tempfile
import zipfile


def main():
    root = Path(subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).strip())
    source_rev = "ad4d5721e0906cd26096facd7d92bfe4b525c7c7"
    scratch = root / "target" / "s14-query-budget"
    scratch.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, CARGO_TARGET_DIR=str(scratch / "build"), CARGO_INCREMENTAL="0",
               CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_TEST_DEBUG="0", CARGO_TERM_COLOR="never")
    with tempfile.TemporaryDirectory(dir=scratch) as temp:
        tmp = Path(temp)
        archive = tmp / "source.zip"
        subprocess.run(["git", "archive", "--format=zip", "--output", str(archive), source_rev,
                        "Cargo.toml", "Cargo.lock", "crates", "docs", "quickstart", "LICENSE", "README.md"],
                       cwd=root, check=True)
        source = tmp / "source"
        with zipfile.ZipFile(archive) as tracked:
            tracked.extractall(source)
        shutil.copyfile(Path(__file__).with_name("query_budget.rs"),
                        source / "crates/ontobase-cli-sdk/tests/s14_query_budget.rs")
        cmd = ["cargo", "+1.90.0", "test", "--offline", "--locked", "-p", "ontobase-cli-sdk",
               "--test", "s14_query_budget", "--", "--nocapture"]
        print("source", source_rev, flush=True)
        print("command", *cmd, flush=True)
        result = subprocess.run(cmd, cwd=source, env=env)
        print("cargo exit", result.returncode, flush=True)
        return result.returncode


if __name__ == "__main__":
    raise SystemExit(main())
