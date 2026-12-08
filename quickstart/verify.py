"""Install two verified OntoBase release assets into a fresh environment and run the demo."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import sysconfig
import tempfile
import time
import tomllib
import urllib.parse
import urllib.request


ROOT = Path(__file__).resolve().parents[1]
LIMIT = 300


def fetch_asset(source, item, dest, deadline):
    name = item["name"]
    if not name or Path(name).name != name or "/" in name or "\\" in name or name in {".", ".."}:
        raise ValueError("invalid artifact filename in manifest")
    if source.startswith(("https://", "http://")):
        address = urllib.parse.urlsplit(source)
        if address.scheme == "http" and address.hostname not in {"127.0.0.1", "localhost", "::1"}:
            raise ValueError("use HTTPS for remote artifacts")
        url = source.rstrip("/") + "/" + urllib.parse.quote(name)
        stream = urllib.request.urlopen(url, timeout=max(0.1, deadline - time.monotonic()))
    else:
        stream = (Path(source) / name).open("rb")
    result = dest / name
    size = 0
    digest = hashlib.sha256()
    with stream, result.open("xb") as output:
        while data := stream.read(1 << 20):
            size += len(data)
            if size > item["bytes"] or time.monotonic() >= deadline:
                raise RuntimeError(f"artifact size or time limit exceeded: {name}")
            digest.update(data)
            output.write(data)
    if size != item["bytes"] or digest.hexdigest() != item["sha256"].lower():
        raise ValueError(f"artifact integrity check failed: {name}")
    return result


def fresh_env(work):
    env = {k: os.environ[k] for k in ("SYSTEMROOT", "WINDIR", "COMSPEC", "SYSTEMDRIVE", "PATHEXT")
           if k in os.environ}
    home = work / "home"
    tmp = work / "tmp"
    for path in (home, tmp, home / "appdata", home / "local"):
        path.mkdir()
    if os.name == "nt":
        system_bins = [Path(env["SYSTEMROOT"]) / "System32", Path(env["SYSTEMROOT"])]
    else:
        system_bins = [Path("/usr/bin"), Path("/bin")]
    env.update(PATH=os.pathsep.join(map(str, [Path(sys.executable).parent, *system_bins])),
               HOME=str(home), USERPROFILE=str(home), TMPDIR=str(tmp), TMP=str(tmp), TEMP=str(tmp),
               LOCALAPPDATA=str(home / "local"), APPDATA=str(home / "appdata"),
               XDG_CACHE_HOME=str(home / "cache"), PIP_CACHE_DIR=str(home / "pip-cache"),
               PIP_CONFIG_FILE=os.devnull, PIP_DISABLE_PIP_VERSION_CHECK="1",
               LANG="C.UTF-8", PYTHONUTF8="1")
    return env


def run(args):
    if not ((3, 11) <= sys.version_info[:2] <= (3, 15)) or platform.python_implementation() != "CPython":
        raise SystemExit("use CPython 3.11–3.15 with pip")
    os_name = {"Windows": "windows", "Linux": "linux"}.get(platform.system())
    # sysconfig queries the interpreter ABI even on Windows hosts where WMI
    # and PROCESSOR_ARCHITECTURE are unavailable to restricted users.
    if not os_name or sysconfig.get_platform().lower() not in {"win-amd64", "linux-x86_64"}:
        raise SystemExit("the RC provides Windows x64 and Linux x86_64 artifacts")
    target = os_name + "-x86_64"
    started = time.monotonic()
    deadline = started + LIMIT
    report = {"platform": target, "system": platform.platform(), "python": platform.python_version(),
              "acquisition": "HTTP transfer" if "://" in args.artifacts else "local RC mirror copy",
              "cold": "new HOME, venv, install directories, pip cache and database",
              "limit_seconds": LIMIT, "stages_seconds": {}}
    with tempfile.TemporaryDirectory(prefix="onto-quickstart-") as scratch:
        work = Path(scratch)
        env = fresh_env(work)
        def command(argv, capture=False):
            return subprocess.run(argv, cwd=work, env=env, check=True, text=True, encoding="utf-8",
                                  timeout=max(0.1, deadline-time.monotonic()), stdout=subprocess.PIPE if capture else None)

        def stage(label, since):
            now = time.monotonic()
            report["stages_seconds"][label] = round(now - since, 3)
            print(f"{label}: {now-since:.3f}s", file=sys.stderr, flush=True)
            return now

        manifest = json.loads(args.manifest.read_text(encoding="utf-8-sig"))
        assets = [a for a in manifest["artifacts"] if a["platform"] == target]
        if len(assets) != 2 or {a["kind"] for a in assets} != {"cli", "wheel"}:
            raise ValueError("expected exactly one CLI and one wheel for " + target)
        downloaded = {a["kind"]: fetch_asset(args.artifacts, a, work, deadline) for a in assets}
        report["assets"] = {a["name"]: a["sha256"].lower() for a in assets}
        tick = stage("acquire_and_verify", started)
        venv = work / "venv"
        command([sys.executable, "-I", "-m", "venv", "--without-pip", str(venv)])
        py = venv / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
        command([str(py), "-I", "-c",
                 "from importlib.util import find_spec; assert find_spec('ontobase') is None"])
        command([sys.executable, "-I", "-m", "pip", "--isolated", "--disable-pip-version-check",
                 "--no-cache-dir", "--python", str(py), "install", "--no-index", "--no-deps",
                 "--no-compile", str(downloaded["wheel"])])
        install_dir = work / "bin"
        install_dir.mkdir()
        cli = install_dir / ("ontobase.exe" if os.name == "nt" else "ontobase")
        shutil.move(downloaded["cli"], cli)
        cli.chmod(0o755)
        report["cli_version"] = command([str(cli), "--version"], capture=True).stdout.strip()
        if report["cli_version"].split()[-1] != manifest["version"]:
            raise RuntimeError("CLI does not match the RC version")
        report["wheel_version"] = command(
            [str(py), "-I", "-c", "from importlib.metadata import version; print(version('ontobase'))"],
            capture=True,
        ).stdout.strip()
        if report["wheel_version"] != manifest["version"]:
            raise RuntimeError("installed wheel does not match the RC version")
        tick = stage("install_wheel_and_cli", tick)
        demo = Path(__file__).with_name("scenario.py")
        wasm = args.module.resolve()
        observed = command([str(py), "-I", str(demo), str(work / "database"), str(cli), str(wasm)], capture=True)
        report["checks"] = json.loads(observed.stdout)
        stage("graph_mcp_action_memory_lake_restore", tick)
        elapsed = time.monotonic() - started
        if elapsed > LIMIT:
            raise RuntimeError(f"Quickstart exceeded {LIMIT}s")
        report["elapsed_seconds"] = round(elapsed, 3)
    report["status"] = "passed"
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", help="RC directory or HTTPS asset base URL")
    parser.add_argument("--manifest", type=Path)
    parser.add_argument("--module", type=Path, default=ROOT / "crates/ontobase-cli-sdk/tests/fixtures/receipt.wasm",
                        help="repository's audited, local deterministic action module")
    parser.add_argument("--output", type=Path, help="also save the JSON observation here")
    options = parser.parse_args()
    if options.artifacts is None or options.manifest is None:
        version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
        series = "v" + ".".join(version.split(".")[:2])
        options.artifacts = options.artifacts or str(ROOT / "dist" / series)
        options.manifest = options.manifest or ROOT / "release" / series / "manifest.json"
    rendered = json.dumps(run(options), ensure_ascii=False, indent=2)
    print(rendered)
    if options.output:
        options.output.parent.mkdir(parents=True, exist_ok=True)
        options.output.write_text(rendered + "\n", encoding="utf-8")
