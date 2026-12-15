"""Run unchanged v0.2.0 upgrade/contract workloads with isolated scratch and logs."""
import argparse
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]
PANEL = ROOT / "docs/validation/phase2/sprint14/product/upgrade"
FROZEN = ROOT / "docs/validation/phase2/sprint15/preflight/contracts"
SCRATCH = ROOT / "target/s16-lake/upgrade"
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target/s16-build")).resolve()


def consumer(script, *args):
    """Redirect old report/scratch paths in memory only. Keep checks and Rust inputs unchanged."""
    path = FROZEN / script
    src = path.read_text(encoding="utf-8").replace("target/s15-contracts", "target/s16-lake/contracts")
    src = src.replace('(HERE/filename)', '(HERE16/filename)').replace('(HERE/"consumer.json")',
                                                                      '(HERE16/"consumer.json")')
    src = src.replace('CARGO_TARGET_DIR=str(TARGET/"build")', 'CARGO_TARGET_DIR=str(TARGET16)')
    # Both old hosts and U7 use the single extracted Git archive below.
    src = src.replace('driver["extract"](root) if args.released', 'OLD16 if args.released')
    namespace = {"__file__": str(path), "__name__": "s16", "HERE16": HERE, "TARGET16": TARGET,
                 "OLD16": SCRATCH/"frozen-74bec21"}
    exec(compile(src, str(path), "exec"), namespace)
    sys.argv = [str(path), *map(str, args)]
    namespace["main"]()


def call(script, *args):
    subprocess.run([sys.executable, "-B", PANEL / script, *args], cwd=ROOT, check=True)


def check_old_tree(root):
    """Do not reuse a stale local host tree across a recheck."""
    revision = "74bec2106c424a88a1480461eda89e91329d3431"
    with tempfile.TemporaryFile(dir=SCRATCH) as stream:
        subprocess.run(["git", "-C", ROOT, "archive", "--format=tar", revision, "Cargo.toml",
                        "Cargo.lock", "crates", "quickstart", "LICENSE", "README.md"],
                       check=True, stdout=stream)
        stream.seek(0)
        with tarfile.open(fileobj=stream) as archive:
            files = {m.name for m in archive if m.isfile()}
            assert files == {file.relative_to(root).as_posix() for file in root.rglob("*") if file.is_file()}
            for name in sorted(files):
                assert (root/name).read_bytes() == archive.extractfile(name).read(), name


def redact_paths(step):
    # Hide machine-local paths in command transcripts. Never transform the
    # observable JSON, digests, compiler diagnostics or status codes.
    replacements = [(ROOT, "<repo>"), (sys.executable, "<python>"), (tempfile.gettempdir(), "<tmp>"),
                    (os.environ.get("CARGO_HOME"), "<cargo>"), (Path.home(), "<home>")]
    selected = {
        "contracts": [HERE/"consumer.log", *HERE.glob("deserialize-*.log")],
        "current": [HERE/"host-candidate.txt", HERE/"u7-old-candidate.log"],
        "old": [HERE/"host-old.txt", HERE/"u7-old-old.log", HERE/"prepare.txt"],
        "read": [HERE/"candidate.txt"],
    }
    for path in selected.get(step, []):
        text = path.read_text(encoding="utf-8")
        for base, token in replacements:
            if base:
                for alias in [str(base), Path(base).as_posix()]:
                    text = re.sub(re.escape(alias), token, text, flags=re.IGNORECASE)
        text = re.sub(r"\\\\\?\\<home>\\[^\s]+?\\Temp\\u\w+", "<isolated>", text)
        text = text.rstrip() + "\n"
        path.write_text(text,encoding="utf-8",newline="\n")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("step", choices=["contracts", "old", "current", "read", "verify"])
    p.add_argument("--cli", type=Path)
    p.add_argument("--wheel", type=Path)
    a = p.parse_args()
    if not __debug__:
        sys.exit("Run without -O")
    if a.step == "verify":
        report = json.loads((HERE/"consumer.json").read_bytes())
        assert report["wire_parse"]["expected_E0277"] == ["ApprovalAuthority","TrustedApproval","WriteLease"]
        for name in report["wire_parse"]["expected_E0277"]:
            raw = (HERE/f"deserialize-{name}.log").read_text(encoding="utf-8")
            assert raw.count("error[E0277]") == 1 and name in raw and "exit_code=101" in raw
        for variant in ["old", "candidate"]:
            text = (HERE/f"u7-old-{variant}.log").read_text(encoding="utf-8")
            for fragment in ("6 passed; 0 failed", "15 passed; 0 failed; 2 ignored",
                             "unchanged_test_files=12", "exit_code=0"):
                assert fragment in text, fragment
        for stage, n in [("read",16), ("restored",14)]:
            data = json.loads((HERE/f"candidate-{stage}.json").read_bytes())
            assert data == json.loads((HERE/f"prepare-{stage}.json").read_bytes())
            assert len(data) == n
        assert json.loads((HERE/"old-candidate.json").read_bytes())["exit_code"] == 0
        print("U1..U6=16 direct + 14 restored U7=2x(6+15) E0277=3/3")
        return
    os.environ.update(CARGO_INCREMENTAL="0", CARGO_PROFILE_TEST_DEBUG="0",
                      CARGO_PROFILE_DEV_DEBUG="0", CARGO_BUILD_JOBS="4", CARGO_TERM_COLOR="never")
    SCRATCH.mkdir(exist_ok=True, parents=True)
    if a.step == "contracts":
        consumer("run.py")
        return
    frozen = SCRATCH/"frozen-74bec21"
    if not frozen.exists():
        assert runpy.run_path(PANEL/"consumer.py")["extract"](SCRATCH) == frozen
    check_old_tree(frozen)
    hosts = SCRATCH/"hosts"
    variant = "old" if a.step == "old" else "candidate"
    if a.step != "read":
        consumer("frozen.py", *(["--released"] if variant == "old" else []),
                 "--target-dir", TARGET, "--log", HERE/f"u7-old-{variant}.log")
        call("build_host.py", "--version", variant, "--work", hosts, "--target-dir", TARGET,
             "--frozen", frozen, "--logs", HERE)
        if a.step == "current":
            return
    binary = "upgrade-fixture-host" + (".exe" if os.name == "nt" else "")
    extra = [] if variant == "old" else ["--wheel", a.wheel.resolve(), "--cli", a.cli.resolve()]
    call("run.py", "prepare" if variant == "old" else "candidate", "--work", SCRATCH/"db",
         "--frozen", frozen, "--host", hosts/variant/binary, "--logs", HERE, *extra)


if __name__ == "__main__":
    step = sys.argv[1] if len(sys.argv) > 1 else ""
    main()
    redact_paths(step)
