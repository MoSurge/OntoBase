"""Bundle the reviewed license notices with an OntoBase maturin wheel (Python 3.11+)."""

import argparse
import base64
import csv
import hashlib
import io
import json
import os
from pathlib import Path
import tempfile
import tomllib
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo


ROOT = Path(__file__).resolve().parents[1]
NOTICE_NAMES = ("LICENSE", "THIRD-PARTY-NOTICES.txt", "RUST-STDLIB-NOTICES.html")


def current_notice_dir():
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    return ROOT / "release" / ("v" + ".".join(version.split(".")[:2]))


def notices(directory):
    # Normalize the checkout's Apache license to its repository LF representation.
    return {name: ((ROOT / name).read_bytes().replace(b"\r\n", b"\n") if name == "LICENSE"
                   else (directory / name).read_bytes()) for name in NOTICE_NAMES}


def record_entry(name, data):
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
    return name, "sha256=" + digest, str(len(data))


def new_entry(name):
    info = ZipInfo(name)  # Fixed DOS epoch; portable regular files.
    info.create_system = 0
    info.external_attr = 0o600 << 16
    return info


def audit_distribution(wheel):
    """Verify the exact final wheel, including added notices, typing files and CycloneDX."""
    with ZipFile(wheel) as archive:
        names = archive.namelist()
        if len(set(names)) != len(names):
            raise ValueError("duplicate wheel entries")
        for name in names:
            if "__pycache__" in name.lower().split("/") or name.lower().endswith((".pyc", ".pyo")):
                raise ValueError(f"Python bytecode/cache in the distribution: {name}")
        record, = [name for name in names if name.endswith(".dist-info/RECORD")]
        prefix = record.removesuffix("RECORD")
        expected = sorted(tuple(row) for row in csv.reader(io.StringIO(archive.read(record).decode())))
        observed = sorted((name, "", "") if name == record else record_entry(name, archive.read(name))
                          for name in names)
        if observed != expected:
            raise ValueError("final wheel RECORD differs from member bytes")
        typing_files = {"ontobase/py.typed", "ontobase/_native.pyi"}
        required = typing_files.union(prefix + "licenses/" + label for label in NOTICE_NAMES)
        if required.difference(names) or not archive.read("ontobase/_native.pyi").strip():
            raise ValueError("final wheel lacks its typing files or notices")
        sbom_name = prefix + "sboms/ontobase-python.cyclonedx.json"
        sbom = json.loads(archive.read(sbom_name))
        if (sbom["bomFormat"] != "CycloneDX" or not sbom["components"]
                or sbom["metadata"]["component"]["name"] != "ontobase-python"):
            raise ValueError("expected the engine build SBOM in the final wheel")
        return {"record_entries": len(names), "typed_files": sorted(typing_files),
                "sbom_components": len(sbom["components"])}


def pack(wheel, notice_dir, destination):
    destination.mkdir(parents=True, exist_ok=True)
    output = destination / wheel.name
    license_data = notices(notice_dir)
    with tempfile.NamedTemporaryFile(dir=destination, delete=False) as scratch:
        temp = Path(scratch.name)
    try:
        with ZipFile(wheel) as source, ZipFile(temp, "w", ZIP_DEFLATED) as target:
            names = source.namelist()
            if len(set(names)) != len(names):
                raise ValueError("duplicate wheel entries")
            record, = [name for name in names if name.endswith(".dist-info/RECORD")]
            prefix = record.removesuffix("RECORD")
            metadata = prefix + "METADATA"
            if any(name.startswith(prefix + "licenses/") or name in {record + ".jws", record + ".p7s"} for name in names):
                raise ValueError("expected an original, unsigned maturin wheel without bundled notices")
            expected = list(csv.reader(io.StringIO(source.read(record).decode())))
            old_entries = [(record, "", "")]
            new_entries = []

            def write(name, data, info=None):
                target.writestr(info or new_entry(name), data, compress_type=ZIP_DEFLATED, compresslevel=6)
                new_entries.append(record_entry(name, data))

            for info in source.infolist():
                name = info.filename
                if name == record:
                    continue
                data = source.read(info)
                old_entries.append(record_entry(name, data))
                if name == metadata:
                    header, body = data.replace(b"\r\n", b"\n").split(b"\n\n", 1)
                    if not header.startswith(b"Metadata-Version: 2.4\n") or b"\nLicense-File:" in header:
                        raise ValueError("expected original core metadata 2.4")
                    fields = [f"License-File: {label}".encode() for label in license_data]
                    data = b"\n".join([header, *fields]) + b"\n\n" + body
                write(name, data, info)
            if sorted(map(tuple, expected)) != sorted(old_entries):
                raise ValueError("input wheel RECORD differs from its member bytes")
            for label, data in license_data.items():
                write(prefix + "licenses/" + label, data)
            index = io.StringIO(newline="")
            csv.writer(index, lineterminator="\n").writerows([*new_entries, (record, "", "")])
            target.writestr(new_entry(record), index.getvalue().encode(), compress_type=ZIP_DEFLATED, compresslevel=6)
        audit_distribution(temp)
        if os.name == "posix":
            # The host artifact uploader reads wheels built by a separate container user.
            temp.chmod(0o644)
        os.replace(temp, output)
    finally:
        temp.unlink(missing_ok=True)
    return output


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("wheel", type=Path, help="Original cp310-abi3 maturin wheel")
    parser.add_argument("--notices", type=Path, default=current_notice_dir())
    parser.add_argument("--output", type=Path, required=True, help="Directory for the distribution-ready wheel")
    args = parser.parse_args()
    print(pack(args.wheel, args.notices, args.output))
