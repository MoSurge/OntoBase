"""Create an RC inventory for the two native executables and two abi3 wheels."""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import tomllib
from zipfile import ZipFile

from wheel_notices import current_notice_dir, notices


ROOT = Path(__file__).resolve().parents[1]


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify_native(stream, platform, name):
    header = stream.read(64)
    if len(header) == 64:
        if platform == "windows-x86_64" and header[:2] == b"MZ":
            pe_offset, = struct.unpack_from("<I", header, 0x3c)
            stream.seek(pe_offset)
            if stream.read(6) == b"PE\0\0\x64\x86":
                return
        if platform == "linux-x86_64" and header[:6] == b"\x7fELF\x02\x01":
            machine, = struct.unpack_from("<H", header, 18)
            if machine == 62:
                return
    raise ValueError(f"Expected {platform} native image: {name}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", type=Path, required=True)
    parser.add_argument("--engine-revision", required=True, help="Git revision of the compiled engine")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--notices", type=Path, default=current_notice_dir())
    parser.add_argument("--status", choices=("release-candidate", "released"), default="release-candidate")
    parser.add_argument("--platform", choices=("windows-x86_64", "linux-x86_64"), help="Create an interim single-platform test inventory")
    args = parser.parse_args()
    if args.platform and args.status == "released":
        parser.error("a released inventory requires both platforms")
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    revision = subprocess.check_output(
        ["git", "rev-parse", "--verify", args.engine_revision + "^{commit}"], cwd=ROOT, text=True
    ).strip()
    artifacts = []
    for platform, executable, wheel_tag in (
        ("windows-x86_64", "ontobase-x86_64-pc-windows-msvc.exe", "win_amd64"),
        ("linux-x86_64", "ontobase-x86_64-unknown-linux-gnu", "manylinux_2_28_x86_64"),
    ):
        if args.platform and args.platform != platform:
            continue
        for kind, name in (("cli", executable), ("wheel", f"ontobase-{version}-cp310-abi3-{wheel_tag}.whl")):
            path = args.artifacts / name
            if kind == "wheel":
                with ZipFile(path) as archive:
                    tag = f"Tag: cp310-abi3-{wheel_tag}"
                    metadata = archive.read(f"ontobase-{version}.dist-info/WHEEL").decode().splitlines()
                    suffix = "_native.pyd" if platform == "windows-x86_64" else "_native.abi3.so"
                    module = "ontobase/" + suffix
                    if tag not in metadata or module not in archive.namelist():
                        raise ValueError(f"Expected a full native wheel with {tag}: {name}")
                    with archive.open(module) as native:
                        verify_native(native, platform, module)
                    prefix = f"ontobase-{version}.dist-info/"
                    headers = archive.read(prefix + "METADATA").decode().split("\n\n", 1)[0].splitlines()
                    if "Name: ontobase" not in headers or f"Version: {version}" not in headers:
                        raise ValueError(f"Wheel metadata does not match the candidate version: {name}")
                    for label, data in notices(args.notices).items():
                        if f"License-File: {label}" not in headers or archive.read(prefix + "licenses/" + label) != data:
                            raise ValueError(f"Missing or incorrect {label} in {name}")
            else:
                with path.open("rb") as binary:
                    verify_native(binary, platform, name)
            artifacts.append(dict(platform=platform, kind=kind, name=name, bytes=path.stat().st_size, sha256=sha256(path)))
    manifest = dict(version=version, status=args.status, engine_revision=revision, artifacts=artifacts)
    args.output.mkdir(parents=True, exist_ok=True)
    (args.output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8", newline="\n")
    (args.output / "SHA256SUMS").write_text(
        "".join(f"{a['sha256']}  {a['name']}\n" for a in artifacts), encoding="utf-8", newline="\n"
    )


if __name__ == "__main__":
    main()
