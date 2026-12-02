"""Host metadata, Cargo test executable discovery and process-level measurements."""

import ctypes
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import time


ROOT = Path(__file__).resolve().parents[1]


def save(path, value):
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False, allow_nan=False) + "\n",
                    encoding="utf-8")


def cmd_text(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True, encoding="utf-8").strip()


def memory_bytes():
    if os.name == "nt":
        class MemoryStatus(ctypes.Structure):
            _fields_ = [("length", ctypes.c_uint32), ("load", ctypes.c_uint32),
                        ("total", ctypes.c_uint64), ("remaining", ctypes.c_uint64 * 6)]
        status = MemoryStatus()
        status.length = ctypes.sizeof(status)
        if not ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
            raise ctypes.WinError()
        return status.total
    if sys.platform.startswith("linux"):
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemTotal:"):
                return int(line.split()[1]) * 1024
    if sys.platform == "darwin":
        return int(cmd_text("sysctl", "-n", "hw.memsize"))
    return None


def cpu_name():
    if os.name == "nt":
        import winreg
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE,
                            r"HARDWARE\DESCRIPTION\System\CentralProcessor\0") as key:
            return winreg.QueryValueEx(key, "ProcessorNameString")[0].strip()
    if sys.platform.startswith("linux"):
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                return line.partition(":")[2].strip()
    return platform.processor() or platform.machine()


def source_digest():
    """Hash repository-relative names and normalized text, including pre-commit fixtures."""
    sources = [ROOT / "Cargo.toml", ROOT / "Cargo.lock"]
    for top in ("crates", "benches"):
        sources.extend(p for p in (ROOT / top).rglob("*")
                       if p.is_file() and p.suffix in {".rs", ".toml", ".py", ".json", ".jsonl"}
                       and not {"results", "__pycache__"}.intersection(p.relative_to(ROOT).parts))
    digest = hashlib.sha256()
    for path in sorted(sources, key=lambda p: p.relative_to(ROOT).as_posix()):
        content = path.read_bytes().replace(b"\r\n", b"\n")
        digest.update(path.relative_to(ROOT).as_posix().encode() + b"\0")
        digest.update(hashlib.sha256(content).digest())
    return digest.hexdigest()


def environment(profile, seed):
    return {
        "started_utc": datetime.now(timezone.utc).isoformat(),
        "profile": profile, "root_seed": seed, "cargo_profile": "release",
        "git_head_at_measurement": cmd_text("git", "rev-parse", "HEAD"),
        "uncommitted_source_at_measurement": bool(cmd_text("git", "status", "--porcelain", "--",
                                                          "Cargo.lock", "Cargo.toml", "crates", "benches")),
        "source_sha256": source_digest(),
        "rustc": cmd_text("rustc", "-vV"), "cargo": cmd_text("cargo", "-V"),
        "python": platform.python_version(), "platform": platform.platform(),
        "architecture": platform.machine(), "cpu": cpu_name(), "logical_cpus": os.cpu_count(),
        "ram_bytes": memory_bytes(), "accelerator": "CPU",
        "cargo_build_jobs": os.environ.get("CARGO_BUILD_JOBS"),
        "rustflags": os.environ.get("RUSTFLAGS", ""),
        "rss_method": ("Kernel PeakWorkingSetSize of test process, sampled every 20 ms and at exit"
                       if os.name == "nt" else "wait4 ru_maxrss of the test process"),
        "timing": "wall clock; Rust compilation excluded from test process timing",
    }


def executable(package, target, output):
    args = ["cargo", "test", "--locked", "--release", "--no-run", "--message-format=json",
            "-p", package, *target]
    log = output / ("build-" + package + "-" + target[-1].strip("-") + ".txt")
    result = subprocess.run(args, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            encoding="utf-8", errors="replace")
    diagnostics = [result.stderr]
    binaries = []
    for line in result.stdout.splitlines():
        msg = json.loads(line)
        if msg["reason"] == "compiler-message":
            diagnostics.append(msg["message"].get("rendered") or "")
        if msg["reason"] == "compiler-artifact" and msg["profile"]["test"] and msg["executable"]:
            binaries.append(Path(msg["executable"]))
    log.write_text(" ".join(args) + "\n" + "".join(diagnostics).replace(str(ROOT), "<workspace>")
                   + f"\nexit={result.returncode}\n", encoding="utf-8")
    if result.returncode or len(binaries) != 1:
        raise RuntimeError(f"expected one compiled test target; see {log}")
    return binaries[0]


def windows_peak(process):
    from ctypes import wintypes
    class Counters(ctypes.Structure):
        _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD),
                    ("peak_working_set", ctypes.c_size_t), ("other", ctypes.c_size_t * 7)]
    counters = Counters()
    counters.cb = ctypes.sizeof(counters)
    if not ctypes.windll.psapi.GetProcessMemoryInfo(
            wintypes.HANDLE(int(process._handle)), ctypes.byref(counters), counters.cb):
        raise ctypes.WinError()
    return counters.peak_working_set


def measured_test(binary, name, log, env, ignored=False):
    args = [str(binary), name, "--exact", "--nocapture"]
    if ignored:
        args.append("--ignored")
    start = time.perf_counter()
    with log.open("wb") as stream, subprocess.Popen(args, cwd=ROOT, env=env, stdout=stream,
                                                     stderr=subprocess.STDOUT) as process:
        try:
            if os.name == "nt":
                peak = 0
                while process.poll() is None:
                    peak = max(peak, windows_peak(process))
                    time.sleep(0.02)
                peak = max(peak, windows_peak(process))
            else:
                _, status, usage = os.wait4(process.pid, 0)
                process.returncode = os.waitstatus_to_exitcode(status)
                peak = usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
        except BaseException:
            if process.poll() is None:
                process.kill()
            raise
    seconds = time.perf_counter() - start
    raw = log.read_text(encoding="utf-8", errors="replace")
    if process.returncode or "test result: ok. 1 passed;" not in raw or not peak:
        raise RuntimeError(f"{name} failed or did not exercise exactly one test; see {log}")
    return raw, {"test": name, "exit_code": process.returncode, "peak_rss_bytes": peak,
                 "elapsed_seconds": seconds}
