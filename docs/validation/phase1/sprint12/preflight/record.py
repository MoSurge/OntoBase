"""Record command, exact combined output and exit status in a UTF-8 log."""
import argparse
import os
from pathlib import Path
import subprocess
import sys
from time import monotonic

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("directory", type=Path)
parser.add_argument("log", type=Path)
parser.add_argument("command", nargs=argparse.REMAINDER)
args = parser.parse_args()
if not args.command:
    parser.error("missing command")
env = dict(os.environ, CARGO_TERM_COLOR="never", CARGO_PROFILE_DEV_DEBUG="0", CARGO_INCREMENTAL="0")
start = monotonic()
with args.log.open("wb") as output:
    output.write(("$ " + " ".join(args.command) + "\n").encode())
    output.flush()
    result = subprocess.run(args.command, cwd=args.directory, env=env, stdout=output, stderr=subprocess.STDOUT)
    output.write(f"\nexit={result.returncode} seconds={monotonic() - start:.3f}\n".encode())
print(f"{args.log.name}: exit={result.returncode}")
sys.exit(result.returncode)
