"""Build the release CLI, native wheel and trusted example host with the pinned Rust toolchain."""
import argparse
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import tomllib

from wheel_notices import ROOT, pack


def build(output, host_dir, notices):
    if platform.machine().lower() not in {"amd64", "x86_64"} or sys.platform not in {"win32", "linux"}:
        raise SystemExit("Requires native Windows MSVC or Linux x86_64")
    windows = sys.platform == "win32"
    suffix = ".exe" if windows else ""
    triple = "x86_64-pc-windows-msvc" if windows else "x86_64-unknown-linux-gnu"
    env = {**os.environ, "RUSTUP_TOOLCHAIN": "1.90.0"}
    rustc = subprocess.check_output(["rustc", "-vV"], env=env, text=True).splitlines()
    cargo = subprocess.check_output(["cargo", "--version"], env=env, text=True).split()
    if f"host: {triple}" not in rustc or "release: 1.90.0" not in rustc or cargo[1] != "1.90.0":
        raise ValueError("Wrong native Rust host")
    if subprocess.check_output([sys.executable, "-m", "maturin", "--version"], text=True).strip() != "maturin 1.16.0":
        raise ValueError("Requires maturin 1.16.0")
    target = Path(env.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
    env["CARGO_TARGET_DIR"] = str(target)
    output.mkdir(parents=True, exist_ok=True)
    host_dir.mkdir(parents=True, exist_ok=True)
    subprocess.run(["cargo", "build", "--locked", "--release", "-p", "ontobase-cli-sdk",
                    "--bin", "ontobase", "--example", "review_host"], check=True, cwd=ROOT, env=env)
    shutil.copy2(target / "release" / ("ontobase" + suffix), output / ("ontobase-" + triple + suffix))
    shutil.copy2(target / "release/examples" / ("review_host" + suffix), host_dir / ("review_host" + suffix))
    with tempfile.TemporaryDirectory() as tmp:
        cmd = [sys.executable, "-m", "maturin", "build", "--locked", "--release", "--manifest-path",
               str(ROOT / "crates/ontobase-python/Cargo.toml"), "--out", tmp, "--interpreter", sys.executable]
        if not windows:
            cmd.extend(["--compatibility", "manylinux_2_28", "--auditwheel", "check", "--strip"])
        subprocess.run(cmd, check=True, cwd=ROOT, env=env)
        wheel, = Path(tmp).glob("*.whl")
        version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
        tag = "win_amd64" if windows else "manylinux_2_28_x86_64"
        if wheel.name != f"ontobase-{version}-cp310-abi3-{tag}.whl":
            raise ValueError(f"Unexpected wheel {wheel.name}")
        print(pack(wheel, notices, output))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--host-dir", type=Path, required=True)
    parser.add_argument("--notices", type=Path, required=True)
    args = parser.parse_args()
    build(args.output.resolve(), args.host_dir.resolve(), args.notices.resolve())
