"""Replay the RDF member inference, recovery and scoped-query regressions."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
ROOT = next(path for path in HERE.parents if (path / "Cargo.lock").is_file())


def run(name, target, args):
    env = dict(os.environ, CARGO_TARGET_DIR=str(ROOT / "target" / "s14-product" / target),
               CARGO_PROFILE_TEST_DEBUG="0", CARGO_PROFILE_DEV_DEBUG="0",
               CARGO_INCREMENTAL="0", CARGO_BUILD_JOBS="3")
    command = ["cargo", "+1.90.0", "test", "--locked", "--offline", *args]
    start = time.monotonic()
    result = subprocess.run(command, cwd=ROOT, env=env, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, check=False)
    elapsed = round(time.monotonic() - start, 3)
    output = result.stdout.decode("utf-8", errors="replace").replace("\r\n", "\n")
    output = output.replace(str(ROOT), "<repo>").replace(ROOT.as_posix(), "<repo>")
    (HERE / f"{name}.log").write_text(output, encoding="utf-8", newline="\n")
    print(f"{name} exit={result.returncode} seconds={elapsed}", flush=True)
    return dict(command=command, elapsed_seconds=elapsed, exit=result.returncode)


def main():
    results = {
        "r2-crash": run("r2-crash", "build", ["-p", "ontobase-cli-sdk", "--lib",
                         "three_formats_recover_before_and_after_first_member_commit", "--", "--nocapture"]),
        "q1": run("q1","build",["-p","ontobase-cli-sdk","--test","rdf_differential","--","--nocapture"]),
        "reasoner": run("reasoner", "reasoner", ["-p", "ontobase-reasoner"]),
        "session": run("session", "build", ["-p", "ontobase-runtime",
                                            "--test", "query_session", "--test", "session_security"]),
        "quarantine": run("quarantine", "build", ["-p", "ontobase-runtime", "--test",
                                                 "query_session", "rdf_hidden_functional_competitor_probe",
                                                 "--", "--nocapture"]),
    }
    (HERE / "results.json").write_text(json.dumps(results, indent=2) + "\n",
                                       encoding="utf-8", newline="\n")
    return int(any(r["exit"] != 0 for r in results.values()))


if __name__ == "__main__":
    sys.exit(main())
