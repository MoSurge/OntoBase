"""Verify one release wheel on the given interpreter in a fresh, external environment."""
import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify(args, log):
    def record(text):
        print(text, file=log, flush=True)
        print(text, flush=True)

    with tempfile.TemporaryDirectory(prefix="onto-abi3-") as temp:
        work = Path(temp).resolve()
        if work.is_relative_to(ROOT):
            raise ValueError("set TMPDIR or TEMP to a location outside the checkout")
        env = dict(os.environ, PYTHONNOUSERSITE="1", PIP_DISABLE_PIP_VERSION_CHECK="1",
                   PIP_CONFIG_FILE=os.devnull, PIP_CACHE_DIR=str(work / "cache"),
                   TMP=str(work), TEMP=str(work), TMPDIR=str(work))
        for key in ("PYTHONPATH", "PYTHONHOME", "VIRTUAL_ENV"):
            env.pop(key, None)

        def run(command):
            record("$ " + subprocess.list2cmdline([str(x) for x in command]))
            since = time.monotonic()
            process = subprocess.run(command, cwd=work, env=env, check=False, stdout=subprocess.PIPE,
                                     stderr=subprocess.STDOUT, text=True, errors="replace", timeout=300)
            record(process.stdout.rstrip())
            record(f"exit={process.returncode} seconds={time.monotonic()-since:.3f}")
            process.check_returncode()

        cli, wheel = args.cli.resolve(), args.wheel.resolve()
        record(f"{wheel.name} sha256={sha256(wheel)}\n{cli.name} sha256={sha256(cli)}")
        tests = ROOT / "crates/ontobase-python/tests"
        for path in (tests / "wheel_contract.py", tests / "archive_contract.py", tests / "published_cancellation.py"):
            shutil.copyfile(path, work / path.name)
        for relative in ("quickstart/phase1.py", "crates/ontobase-runtime/tests/chk08/ontology.json"):
            (work / relative).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / relative, work / relative)
        run([args.python, "-I", "-m", "venv", work / "env"])
        py = work / "env" / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
        run([py, "-I", "-m", "pip", "--isolated", "install", "--no-cache-dir", "--no-index",
             "--no-deps", "--only-binary", ":all:", wheel])
        run([py, "-I", "-c", "import sys, sysconfig, platform, pathlib, importlib.metadata as m; "
             "from ontobase import _native; "
             "assert (3,11) <= sys.version_info[:2] <= (3,15) and sys.implementation.name == 'cpython'; "
             "assert sysconfig.get_platform().lower() in ('win-amd64','linux-x86_64'); "
             "assert not int(sysconfig.get_config_var('Py_GIL_DISABLED') or 0); "
             "assert m.version('ontobase') == '0.2.0'; "
             "assert pathlib.Path(_native.__file__).resolve().is_relative_to(pathlib.Path(sys.prefix).resolve()); "
             "print(sys.version, sysconfig.get_platform(), _native.__file__, m.version('ontobase'))"])
        # These scripts share fixture builders in their copied, source-free directory.
        run([py, "-E", "-s", work / "wheel_contract.py"])
        run([py, "-E", "-s", work / "published_cancellation.py"])
        run([py, "-E", "-s", work / "archive_contract.py", "--cli", cli])
        run([py, "-I", work / "quickstart/phase1.py"])
        record("cell_exit=0")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--python", required=True, help="CPython 3.11–3.15 interpreter")
    parser.add_argument("--wheel", required=True, type=Path)
    parser.add_argument("--cli", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    options = parser.parse_args()
    options.output.parent.mkdir(parents=True, exist_ok=True)
    with options.output.open("w", encoding="utf8", newline="\n") as output:
        verify(options, output)
