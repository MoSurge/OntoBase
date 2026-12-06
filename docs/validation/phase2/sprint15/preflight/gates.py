"""Run a baseline workspace gate and retain both output streams in execution order."""
import argparse
from datetime import datetime, timezone
import os
from pathlib import Path
import platform
import shutil
import subprocess
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[4]
GATES = {
    "fmt": ["cargo", "fmt", "--all", "--", "--check"],
    "clippy": ["cargo", "clippy", "--locked", "--workspace", "--all-targets", "--", "-D", "warnings"],
    "deny": ["cargo", "deny", "check", "--deny", "warnings"],
    "msrv": ["cargo", "+1.90.0", "build", "--locked", "--workspace"],
    "test": ["cargo", "test", "--locked", "--workspace"],
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gate", choices=GATES)
    parser.add_argument("--output", type=Path, default=HERE / "gates",
                        help="Directory for this revision's gate transcripts")
    args = parser.parse_args()
    env = dict(os.environ, CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0",
               CARGO_PROFILE_TEST_DEBUG="0", CARGO_BUILD_JOBS="4", CARGO_TERM_COLOR="never")
    profile = "msrv" if args.gate == "msrv" else "stable"
    env["CARGO_TARGET_DIR"] = str(ROOT / "target/s15-workspace" / profile)
    if args.gate == "test":
        for k in ("PYTHONHOME", "PYTHONPATH", "PYO3_PYTHON", "VIRTUAL_ENV"):
            env.pop(k, None)
        env["PYO3_NO_PYTHON"] = "1"
        executables = ("python", "python3", "py") if os.name == "nt" else ("python", "python3")
        env["PATH"] = os.pathsep.join(p for p in env["PATH"].split(os.pathsep)
                                      if p and not any(shutil.which(n, path=p) for n in executables))
        if any(shutil.which(n, path=env["PATH"]) for n in executables):
            raise RuntimeError("Test subprocess can still resolve a Python interpreter")
    logs = args.output
    logs.mkdir(parents=True, exist_ok=True)
    with (logs / f"{args.gate}.log").open("wb") as log:
        def record(line):
            log.write((line + "\n").encode("utf-8"))
            log.flush()
        record("started_utc=" + datetime.now(timezone.utc).isoformat())
        record("source=" + subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip())
        record("platform=" + platform.platform())
        record("CARGO_TARGET_DIR=<repo>/target/s15-workspace/" + profile)
        if args.gate == "test":
            record("PYO3_NO_PYTHON=1 python_on_test_PATH=false")
        record("$ " + " ".join(GATES[args.gate]))
        start = time.monotonic()
        result = subprocess.run(GATES[args.gate], cwd=ROOT, env=env, stdout=log, stderr=subprocess.STDOUT)
        record(f"exit={result.returncode} elapsed_seconds={time.monotonic()-start:.3f}")
    print(f"{args.gate} exit={result.returncode}", flush=True)
    return result.returncode


if __name__ == "__main__":
    raise SystemExit(main())
