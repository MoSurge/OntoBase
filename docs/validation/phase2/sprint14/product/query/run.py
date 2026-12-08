"""Run the bounded SPARQL algebra and paired-store public-wire checks."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]


def main():
    env = dict(os.environ, CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0",
               CARGO_PROFILE_TEST_DEBUG="0", CARGO_TERM_COLOR="never")
    env.setdefault("CARGO_TARGET_DIR", str(ROOT / "target/s14-product/build"))
    results = {}
    for name, args in {
        "algebra": ["--lib", "language::sparql::tests"],
        "exchange": ["--test", "rdf_exchange"],
        "names-and-policies": ["--test", "rdf_scope"],
        "q5": ["--test", "rdf_noninterference"],
    }.items():
        command = ["cargo", "+1.90.0", "test", "--offline", "--locked", "-p",
                   "ontobase-cli-sdk", *args, "--", "--nocapture"]
        started = time.monotonic()
        process = subprocess.run(command, env=env, cwd=ROOT,
                                 stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False)
        output = process.stdout.decode("utf-8", errors="replace").replace(str(ROOT), "<checkout>")
        seconds = round(time.monotonic() - started, 3)
        (HERE / f"{name}.log").write_text(
            "$ " + " ".join(command) + "\n" + output.replace("\r\n", "\n")
            + f"\nexit={process.returncode} seconds={seconds}\n", encoding="utf-8", newline="\n"
        )
        results[name] = {"exit": process.returncode, "seconds": seconds}
        print(name, results[name], flush=True)
    started = time.monotonic()
    external = subprocess.run([sys.executable, str(HERE / "public_contract.py")], env=env, cwd=ROOT)
    results["public-contract"] = {"exit": external.returncode,
                                  "seconds": round(time.monotonic() - started, 3)}
    (HERE / "results.json").write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
    return int(any(result["exit"] for result in results.values()))


if __name__ == "__main__":
    sys.exit(main())
