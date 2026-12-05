"""Run W1–W4 product tests and compare all values in a separate official Vortex process."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]


def run(args, log, env=None):
    with log.open("wb") as stream:
        child = subprocess.run(args, cwd=ROOT, env=env, stdout=stream, stderr=subprocess.STDOUT)
    print(f"{log.name} exit={child.returncode}", flush=True)
    if child.returncode:
        raise SystemExit(child.returncode)


def run_measured(args, log, env):
    with log.open("wb") as stream:
        proc = subprocess.Popen(args, cwd=ROOT, stdout=stream, stderr=subprocess.STDOUT, env=env)
        if os.name == "nt":
            import ctypes
            from ctypes import wintypes

            class Counters(ctypes.Structure):
                _fields_ = [("cb", wintypes.DWORD), ("PageFaultCount", wintypes.DWORD)] + [
                    (key, ctypes.c_size_t) for key in
                    ("PeakWorkingSetSize", "WorkingSetSize", "QuotaPeakPagedPoolUsage",
                     "QuotaPagedPoolUsage", "QuotaPeakNonPagedPoolUsage", "QuotaNonPagedPoolUsage",
                     "PagefileUsage", "PeakPagefileUsage")]
            info = Counters()
            info.cb = ctypes.sizeof(info)
            query = ctypes.WinDLL("psapi", use_last_error=True).GetProcessMemoryInfo
            query.argtypes = (wintypes.HANDLE, ctypes.POINTER(Counters), wintypes.DWORD)
            code = proc.wait()
            if not query(wintypes.HANDLE(int(proc._handle)), ctypes.byref(info), info.cb):
                raise ctypes.WinError(ctypes.get_last_error())
            peak = info.PeakWorkingSetSize
        else:
            _, status, usage = os.wait4(proc.pid, 0)
            proc.returncode = code = os.waitstatus_to_exitcode(status)
            peak = usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
    print(f"{log.name} exit={code} peak_rss_bytes={peak}", flush=True)
    if code:
        raise SystemExit(code)
    return peak


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--profile", choices=["ci", "release"], default="release")
    ap.add_argument("--output", type=Path, required=True)
    args = ap.parse_args()
    out = args.output.resolve()
    out.mkdir(exist_ok=True, parents=True)
    release = ["--release"] if args.profile == "release" else []
    build = ["cargo", "test", "--locked", *release, "--no-run", "--lib", "-p",
             "ontobase-storage-local", "--message-format=json"]
    run(build, out / "build-product.jsonl")
    binary = None
    for line in (out / "build-product.jsonl").read_text(encoding="utf8").splitlines():
        if not line.startswith("{"):
            continue
        obj = json.loads(line)
        if obj.get("target", {}).get("name") == "ontobase_storage_local" and obj.get("executable"):
            binary = obj["executable"]
    if binary is None:
        raise RuntimeError("Cargo did not report the product test executable")
    target = Path(os.environ.get("ONTOBASE_VORTEX_READER_TARGET",
                                 ROOT / "target/phase1/sprint12/official-vortex")).resolve()
    run(["cargo", "+1.90.0", "build", "--locked", "--manifest-path", str(HERE / "reader/Cargo.toml"),
         "--target-dir", str(target)], out / "build-reader.txt")
    reader = target / "debug" / ("official-vortex-reader.exe" if os.name == "nt" else "official-vortex-reader")
    with tempfile.TemporaryDirectory() as fixtures:
        env = dict(os.environ, ONTOBASE_WARM_VALIDATION_DIR=fixtures)
        peak = run_measured([binary, "warm::tests::", "--include-ignored", "--nocapture",
                             "--test-threads=1"], out / "product-release.txt", env)
        reader_peak = run_measured([reader, fixtures], out / "official-reader.txt", env)
        hashes = {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(Path(fixtures).iterdir())}
    (out / "summary.json").write_text(json.dumps(
        {"profile": args.profile, "platform": platform.platform(), "rust_msrv_reader": "1.90.0",
         "vortex_reader": "0.69.0", "product_exit": 0, "reader_exit": 0,
         "product_peak_rss_bytes": peak, "reader_peak_rss_bytes": reader_peak, "fixture_sha256": hashes},
        indent=2) + "\n", encoding="utf8")


if __name__ == "__main__":
    main()
