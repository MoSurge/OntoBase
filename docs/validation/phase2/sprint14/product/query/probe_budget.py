"""Exercise the evaluator's internal probe quota on an archived product revision."""
import argparse
import io
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]
SOURCE = "2b9e74807c71a864254350fcd62e2918e5d8905b"
CASE = "exact_probe_quota_on_two_consecutive_edges"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--revision", default=SOURCE)
    parser.add_argument("--work", type=Path, default=ROOT / "target/s14-product/budget-probe")
    parser.add_argument("--target-dir", type=Path, default=ROOT / "target/s14-product/build")
    args = parser.parse_args()
    args.work.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, CARGO_TARGET_DIR=str(args.target_dir.resolve()), CARGO_INCREMENTAL="0",
               CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_TEST_DEBUG="0", CARGO_TERM_COLOR="never")
    archive = subprocess.check_output(
        ["git", "archive", "--format=tar", args.revision, "Cargo.toml", "Cargo.lock", "crates"],
        cwd=ROOT,
    )
    with tempfile.TemporaryDirectory(prefix="source-", dir=args.work.resolve()) as tmp:
        src = Path(tmp)
        with tarfile.open(fileobj=io.BytesIO(archive)) as tree:
            tree.extractall(src, filter="data")
        # Production modules and existing tests are unchanged; add only the test to this copy.
        tests = src / "crates/ontobase-cli-sdk/src/language/sparql/tests.rs"
        with tests.open("ab") as out:
            out.write(b"\n")
            out.write((HERE / "probe_budget.rs").read_bytes())
        command = ["cargo", "+1.90.0", "test", "--offline", "--locked", "-p", "ontobase-cli-sdk",
                   "--lib", f"language::sparql::tests::{CASE}", "--", "--exact", "--nocapture"]
        print("source_revision=" + args.revision, flush=True)
        print("$ " + " ".join(command), flush=True)
        result = subprocess.run(command, cwd=src, env=env, check=False,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        output = result.stdout.decode("utf-8", errors="replace").replace(str(src), "<source>")
        print(output, end="" if output.endswith("\n") else "\n")
        print(f"exit={result.returncode}")
        result.check_returncode()
        assert "1 passed; 0 failed" in output and "probe-limit=2 rows=1" in output


if __name__ == "__main__":
    main()
