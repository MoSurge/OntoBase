"""Smoke-test the published CLI and wheel offline, before testing candidate upgrades."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[5]
CHECK = """
import importlib.metadata
from pathlib import Path
import sys
from ontobase import OntoBase
import ontobase

assert Path(ontobase.__file__).resolve().is_relative_to(Path(sys.prefix))
assert importlib.metadata.version("ontobase") == "0.2.0"
with OntoBase.open(Path.cwd() / "db", tenant=7) as db:
    print(db.snapshot().commit)
"""


def main():
    assets = ROOT / "dist" / "v0.2"
    manifest = json.loads((ROOT / "release/v0.2/manifest.json").read_bytes())
    platform = {"win32": "windows-x86_64", "linux": "linux-x86_64"}[sys.platform]
    host = {}
    for item in manifest["artifacts"]:
        if item["platform"] != platform:
            continue
        path = assets / item["name"]
        with path.open("rb") as src:
            digest = hashlib.file_digest(src, "sha256").hexdigest()
        if digest != item["sha256"] or path.stat().st_size != item["bytes"]:
            raise ValueError(f"release manifest mismatch: {path.name}")
        host[item["kind"]] = path
    with tempfile.TemporaryDirectory(prefix="s14-old-consumer-") as tmp:
        work = Path(tmp).resolve()
        if work.is_relative_to(ROOT):
            raise ValueError("use a temporary directory outside the checkout")
        env = {k: v for k, v in os.environ.items() if k not in {"PYTHONPATH", "PYTHONHOME"}}
        env["PIP_CONFIG_FILE"] = os.devnull

        def run(*args):
            return subprocess.check_output(args, cwd=work, env=env, text=True).strip()

        version = run(host["cli"], "--version")
        if version.split()[-1] != "0.2.0":
            raise ValueError(f"unexpected CLI version: {version}")
        run(sys.executable, "-m", "venv", "--without-pip", "env")
        py = work / ("env/Scripts/python.exe" if os.name == "nt" else "env/bin/python")
        run(sys.executable, "-m", "pip", "--python", py, "--disable-pip-version-check",
            "--no-cache-dir", "install", "--no-index", "--no-deps", host["wheel"])
        epochs = [run(py, "-I", "-c", CHECK) for _ in range(2)]
        if not epochs[0].isdecimal() or epochs[0] != epochs[1]:
            raise ValueError(f"empty database epoch changed across reopen: {epochs}")
        print(f"{platform}, Python {sys.version.split()[0]}, CLI {version}, installed wheel 0.2.0")
        print(f"native opens in two processes=2/2, tenant=7, branch=main, epochs={epochs}")


if __name__ == "__main__":
    main()
