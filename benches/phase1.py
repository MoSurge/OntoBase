"""Phase 1 workloads. Use the original golden data and fail closed on empty tests."""
import hashlib
import json
import re
import subprocess
import sys
from measure import ROOT, executable, measured_test, save


def command(argv, dest, env):
    with dest.open("w", encoding="utf-8") as log:
        log.write(json.dumps(list(map(str, argv)), ensure_ascii=False) + "\n")
        log.flush()
        result = subprocess.run(argv, cwd=ROOT, env=env, stdout=log, stderr=subprocess.STDOUT)
        log.write(f"\nexit={result.returncode}\n")
    if result.returncode:
        raise RuntimeError(f"exit {result.returncode}: {dest}")


def multimodal(profile, output, env, source):
    def inventory():
        files = {}
        for corpus in ("real", "synthetic", "synthetic-ci", "corpus"):
            if profile == "release" and not (source / corpus).is_dir():
                raise ValueError(f"missing frozen input directory: {corpus}")
            for path in sorted((source / corpus).rglob("*")):
                if path.is_file():
                    with path.open("rb") as data:
                        files[path.relative_to(source).as_posix()] = {
                            "sha256": hashlib.file_digest(data, "sha256").hexdigest(),
                            "bytes": path.stat().st_size, "mtime_ns": path.stat().st_mtime_ns}
        return files

    before = inventory()
    save(output / "inputs-before.json", before)
    try:
        command([sys.executable, ROOT / "benches/sprint10/run.py", "--base", source,
                 "--profile", profile, "--output", output], output / "run.log", env)
    finally:
        after = inventory()
        save(output / "inputs-after.json", after)
        if after != before:
            raise RuntimeError("frozen Sprint 10 inputs changed during the run")
    verdict = json.loads((output / "gates.json").read_text(encoding="utf-8"))
    return {"exit_code": 0, "gates": verdict, "panel": "summary.json", "seed": 42}


def memory(profile, output, env):
    binary = executable("ontobase-cli-sdk", ["--test", "week14"], output)
    cases = (("sprint11::chk03_release", "stream_sprint11::telemetry_100hz_release")
             if profile == "release" else
             ("sprint11::managed_recursive_memory_smoke", "stream_sprint11::raw_failure_replay_and_lost_response"))
    return {case: measured_test(binary, case, output / (case.split("::")[-1] + ".log"),
                                env, ignored=profile == "release")[1] for case in cases}


def archive(profile, output, env):
    base = ROOT / "docs/validation/phase1/sprint12/implementation"
    for suite in ("warm", "cold"):
        dest = output / suite
        dest.mkdir(exist_ok=True)
        command([sys.executable, base / suite / "run.py", "--profile", profile,
                 "--output", dest], output / f"{suite}.log", env)
    counts = {}
    for package, binary, name in [("ontobase-storage-local", ["--lib"], "bundle::tests::"),
                                  ("ontobase-cli-sdk", ["--test", "catalog_diff"], "bundle_")]:
        log = output / f"{package}.log"
        command(["cargo", "test", "--locked", "--release", "-p", package, *binary, name,
                 "--", "--include-ignored", "--nocapture"], log, env)
        passed = sum(map(int, re.findall(r"test result: ok\. (\d+) passed;", log.read_text(encoding="utf-8"))))
        if not passed:
            raise RuntimeError(f"empty bundle workload: {log}")
        counts[package] = passed
    return {"exit_code": 0, "bundle_cases": counts, "official_reader_logs": ["warm.log", "cold.log"]}
