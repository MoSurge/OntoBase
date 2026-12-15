"""Exercise the final platform bytes, including the consumer installation outside the source tree."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]


def capture(cmd, log, cwd=None, env=None):
    with log.open("w", encoding="utf-8", newline="\n") as stream:
        print(subprocess.list2cmdline(list(map(str, cmd))), file=stream, flush=True)
        result = subprocess.run(cmd, cwd=cwd, env=env, stdout=stream, stderr=subprocess.STDOUT)
        print(f"exit={result.returncode}", file=stream)
    if result.returncode:
        print(log.read_text(encoding="utf-8", errors="replace")[-8000:], file=sys.stderr)
        result.check_returncode()


def audit_linux(cli, wheel, logs):
    capture(["auditwheel", "show", wheel], logs / "auditwheel.txt")
    with tempfile.TemporaryDirectory() as tmp:
        files = [cli]
        with zipfile.ZipFile(wheel) as archive:
            for i, member in enumerate(archive.infolist()):
                with archive.open(member) as src:
                    if src.read(4) == b"\x7fELF":
                        local = Path(tmp) / f"elf-{i}"
                        with local.open("wb") as dst:
                            dst.write(b"\x7fELF")
                            shutil.copyfileobj(src, dst)
                        files.append(local)
        if len(files) < 2:
            raise ValueError("Missing ELF extension")
        for i, path in enumerate(files):
            log = logs / f"readelf-{i}.txt"
            capture(["readelf", "-WV", path], log)
            info = log.read_text(encoding="utf-8")
            needs = info.partition("Version needs section")[2]
            names = re.findall(r"\bName: (GLIBC_\S+)", needs)
            if not names or any(not re.fullmatch(r"GLIBC_\d+(?:\.\d+)+", s) for s in names):
                raise ValueError(f"Unrecognized or missing ELF GLIBC requirements: {names}")
            maximum = max(tuple(map(int, s[6:].split("."))) for s in names)
            if maximum > (2, 28):
                raise ValueError(f"ELF requires GLIBC_{maximum}")
            with log.open("a", encoding="utf-8") as f:
                print(f"maximum_required_glibc={'.'.join(map(str, maximum))}", file=f)
            linkage_log = logs / f"elf-linkage-{i}.txt"
            capture(["readelf", "-Wld", path], linkage_log)
            linkage = linkage_log.read_text(encoding="utf-8")
            needed = set(re.findall(r"\(NEEDED\).*?Shared library: \[([^\]]+)\]", linkage))
            allowed = {"libgcc_s.so.1", "librt.so.1", "libpthread.so.0", "libm.so.6", "libdl.so.2",
                       "libc.so.6", "ld-linux-x86-64.so.2", "libutil.so.1"}
            if not needed or needed - allowed:
                raise ValueError(f"Unexpected DT_NEEDED entries in {path.name}: {needed - allowed}")
            loaders = re.findall(r"Requesting program interpreter: ([^\]]+)\]", linkage)
            if loaders != (["/lib64/ld-linux-x86-64.so.2"] if i == 0 else []):
                raise ValueError(f"Unexpected PT_INTERP in {path.name}: {loaders}")


def interpreter(minor):
    if sys.platform == "linux":
        return Path(f"/opt/python/cp3{minor}-cp3{minor}/bin/python")
    cache = Path(os.environ["RUNNER_TOOL_CACHE"]) / "Python"
    choices = sorted((p for p in cache.glob(f"3.{minor}.*/x64/python.exe")
                      if re.fullmatch(r"3\.\d+\.\d+", p.parents[1].name)),
                     key=lambda p: tuple(map(int,p.parents[1].name.split("."))))
    if not choices:
        raise ValueError(f"Missing CPython 3.{minor} in runner toolcache")
    return choices[-1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("artifacts", "host-dir", "notices", "output"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--revision", default="HEAD")
    parser.add_argument("--interpreters", type=Path, help='JSON mapping each "3.11" through "3.15" to a local interpreter path')
    parser.add_argument("--only", choices=["all", "matrix", "quickstart", "examples", "audit"], default="all")
    args = parser.parse_args()
    logs, assets, host_dir = args.output.resolve(), args.artifacts.resolve(), args.host_dir.resolve()
    logs.mkdir(parents=True, exist_ok=True)
    platform = "windows-x86_64" if os.name == "nt" else "linux-x86_64"
    py = sys.executable
    capture([py, ROOT / "release/inventory.py", "--platform", platform, "--artifacts", assets,
             "--notices", args.notices.resolve(), "--output", logs, "--engine-revision", args.revision], logs / "inventory.txt")
    manifest = json.loads((logs / "manifest.json").read_bytes())
    version = manifest["version"]
    cargo = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    python = tomllib.loads((ROOT / "crates/ontobase-python/pyproject.toml").read_text(encoding="utf-8"))
    if not version == cargo["workspace"]["package"]["version"] == python["project"]["version"]:
        raise ValueError("manifest, Cargo and Python versions must agree")
    files = {item["kind"]: assets / item["name"] for item in manifest["artifacts"]}
    cli, wheel = files["cli"], files["wheel"]
    if args.only in ("all", "audit"):
        capture([py, "-m", "twine", "check", "--strict", wheel], logs / "twine.txt")
        capture([py, ROOT / "release/check_pypi_readme.py", wheel], logs / "pypi-readme.txt")
        if os.name != "nt":
            audit_linux(cli, wheel, logs)
    if args.only in ("all", "matrix"):
        versions = [f"3.{minor}" for minor in range(11, 16)]
        if args.interpreters:
            selected = json.loads(args.interpreters.read_text(encoding="utf-8"))
            if set(selected) != set(versions) or not all(Path(p).is_absolute() for p in selected.values()):
                raise ValueError("Supply an absolute interpreter path for each of the five minors")
        else:
            selected = {f"3.{minor}": interpreter(minor) for minor in range(11, 16)}
        for v in versions:
            cmd = [py, ROOT / "quickstart/wheel_matrix.py", "--python", selected[v], "--version", version,
                   "--minor", v, "--typing", "--w3c", "--wheel", wheel, "--cli", cli, "--output", logs / f"cp{v}.txt"]
            subprocess.run(cmd, check=True)
    if args.only in ("all", "quickstart"):
        for n in range(1, 4):
            capture([py, ROOT / "quickstart/verify.py", "--artifacts", assets, "--manifest", logs / "manifest.json",
                     "--output", logs / f"quickstart-{n}.json"], logs / f"quickstart-{n}.txt")
    if args.only in ("all", "examples"):
        with tempfile.TemporaryDirectory() as temp:
            venv = Path(temp) / "env"
            capture([py, "-I", "-m", "venv", venv], logs / "example-env.txt")
            consumer = venv / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
            capture([consumer, "-I", "-m", "pip", "--isolated", "install", "--no-deps", "--no-index", wheel], logs / "example-install.txt")
            host = host_dir / ("review_host.exe" if os.name == "nt" else "review_host")
            capture([consumer, ROOT / "examples/run.py", "--offline", "--cli", cli, "--host", host], logs / "examples.txt", cwd=temp)
            capture([consumer, "-I", ROOT / "examples/rdf-sparql/run.py", "--cli", cli],
                    logs / "example-rdf-sparql.txt", cwd=temp)
    print(f"{args.only} passed: {platform} {version}")


if __name__ == "__main__":
    main()
