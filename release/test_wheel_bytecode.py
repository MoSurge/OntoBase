"""Exercise the packaging and audit boundaries with a populated source bytecode cache."""

import argparse
import csv
import io
import os
import py_compile
import stat
import tempfile
from pathlib import Path
from zipfile import ZipFile

from wheel_notices import ROOT, audit_distribution, record_entry


SOURCE = ROOT / "crates/ontobase-python/python/ontobase"


def prepare():
    cached = Path(py_compile.compile(str(SOURCE / "sdk.py"), doraise=True))
    if not cached.is_file():
        raise AssertionError("expected a real SDK bytecode cache before building")
    print(f"source bytecode present before build: {cached.relative_to(ROOT)}")


def verify(wheel):
    if wheel.is_dir():
        wheel, = wheel.glob("*.whl")
    if os.name == "posix":
        mode = stat.S_IMODE(wheel.stat().st_mode)
        if mode != 0o644:
            raise AssertionError(f"expected final wheel mode 0644, got {mode:04o}: {wheel.name}")
        print(f"final wheel POSIX mode={mode:04o}")
    cached = list((SOURCE / "__pycache__").glob("*.pyc"))
    if not cached:
        raise AssertionError("bytecode regression requires a populated source cache")
    report = audit_distribution(wheel)
    print(f"source cache entries={len(cached)}; final wheel entries={report['record_entries']}; "
          f"final wheel bytecode/cache entries=0; wheel={wheel.name}")
    variants = ("ontobase/__pycache__/marker", "ontobase/obsolete.pyc", "ontobase/obsolete.pyo")
    with tempfile.TemporaryDirectory() as scratch:
        artifact = Path(scratch) / "polluted.whl"
        for name in variants:
            record = "ontobase-0.dist-info/RECORD"
            contents = b"local cache fixture"
            rows = io.StringIO(newline="")
            csv.writer(rows).writerows([record_entry(name, contents), (record, "", "")])
            with ZipFile(artifact, "w") as archive:
                archive.writestr(name, contents)
                archive.writestr(record, rows.getvalue())
            try:
                audit_distribution(artifact)
            except ValueError as exc:
                if str(exc) != f"Python bytecode/cache in the distribution: {name}":
                    raise
            else:
                raise AssertionError(f"release audit accepted {name}")
    print(f"RECORD-consistent bytecode/cache negative controls rejected={len(variants)}/{len(variants)}")


if __name__ == "__main__":
    commands = argparse.ArgumentParser(description=__doc__)
    cases = commands.add_subparsers(dest="command", required=True)
    cases.add_parser("prepare")
    cases.add_parser("verify").add_argument("wheel", type=Path, help="final wheel or its directory")
    options = commands.parse_args()
    if options.command == "prepare":
        prepare()
    else:
        verify(options.wheel)
