"""Create an RC inventory for the two native executables and two abi3 wheels."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tomllib
from zipfile import ZipFile

from wheel_notices import notices


ROOT = Path(__file__).resolve().parents[1]


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", type=Path, required=True)
    parser.add_argument("--engine-revision", required=True, help="Git revision of the compiled engine")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--notices", type=Path, default=ROOT / "release/v0.1")
    args = parser.parse_args()
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    revision = subprocess.check_output(
        ["git", "rev-parse", "--verify", args.engine_revision + "^{commit}"], cwd=ROOT, text=True
    ).strip()
    artifacts = []
    for platform, executable, wheel_tag in (
        ("windows-x86_64", "ontobase-x86_64-pc-windows-msvc.exe", "win_amd64"),
        ("linux-x86_64", "ontobase-x86_64-unknown-linux-gnu", "manylinux_2_28_x86_64"),
    ):
        for kind, name in (("cli", executable), ("wheel", f"ontobase-{version}-cp310-abi3-{wheel_tag}.whl")):
            path = args.artifacts / name
            if kind == "wheel":
                with ZipFile(path) as archive:
                    tag = f"Tag: cp310-abi3-{wheel_tag}"
                    metadata = archive.read(f"ontobase-{version}.dist-info/WHEEL").decode().splitlines()
                    if tag not in metadata or not any(p.endswith((".pyd", ".so")) for p in archive.namelist()):
                        raise ValueError(f"Expected a full native wheel with {tag}: {name}")
                    prefix = f"ontobase-{version}.dist-info/"
                    headers = archive.read(prefix + "METADATA").decode().split("\n\n", 1)[0].splitlines()
                    for label, data in notices(args.notices).items():
                        if f"License-File: {label}" not in headers or archive.read(prefix + "licenses/" + label) != data:
                            raise ValueError(f"Missing or incorrect {label} in {name}")
            else:
                with path.open("rb") as binary:
                    if not binary.read(4).startswith(b"MZ" if platform.startswith("win") else b"\x7fELF"):
                        raise ValueError(f"Invalid executable format: {name}")
            artifacts.append(dict(platform=platform, kind=kind, name=name, bytes=path.stat().st_size, sha256=sha256(path)))
    manifest = dict(version=version, status="release-candidate", engine_revision=revision, artifacts=artifacts)
    args.output.mkdir(parents=True, exist_ok=True)
    (args.output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8", newline="\n")
    (args.output / "SHA256SUMS").write_text(
        "".join(f"{a['sha256']}  {a['name']}\n" for a in artifacts), encoding="utf-8", newline="\n"
    )


if __name__ == "__main__":
    main()
