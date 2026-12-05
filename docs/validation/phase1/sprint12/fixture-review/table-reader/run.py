"""Run the official Apache Iceberg reader against an existing immutable table."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from urllib.request import urlopen
from shutil import copyfileobj


def sha256(path):
    with path.open("rb") as data:
        return hashlib.file_digest(data, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jdk", required=True, type=Path, help="JDK 21 home")
    parser.add_argument("--tools", required=True, type=Path)
    parser.add_argument("--table", required=True, type=Path)
    parser.add_argument("--fetch", action="store_true", help="download missing pinned reader jars")
    parser.add_argument("--log", required=True, type=Path)
    parser.add_argument("--inputs", required=True, type=Path)
    args = parser.parse_args()
    here = Path(__file__).resolve().parent
    tools = args.tools.resolve()
    tools.mkdir(parents=True, exist_ok=True)
    jars = []
    for dep in json.loads((here / "jars.json").read_text(encoding="utf-8")):
        path = tools / dep["file"]
        if not path.exists() and args.fetch:
            with urlopen(dep["url"], timeout=240) as response, path.open("wb") as out:
                copyfileobj(response, out)
        if not path.is_file() or sha256(path) != dep["sha256"]:
            raise ValueError(f"missing or incorrect upstream artifact {path.name}")
        jars.append(str(path))
    table = args.table.resolve(strict=True)
    args.inputs.write_text(json.dumps([
        {"file": p.relative_to(table).as_posix(), "bytes": p.stat().st_size, "sha256": sha256(p)}
        for p in sorted(table.rglob("*")) if p.is_file()
    ], indent=2) + "\n", encoding="utf-8")
    suffix = ".exe" if os.name == "nt" else ""
    java = args.jdk.resolve(strict=True) / "bin"
    with args.log.open("wb") as log, tempfile.TemporaryDirectory(dir=tools) as classes:
        commands = [
            [java / ("java" + suffix), "-version"],
            [java / ("javac" + suffix), "-cp", os.pathsep.join(jars), "-d", classes,
             here / "ReadFixture.java"],
            [java / ("java" + suffix), "-Dorg.slf4j.simpleLogger.defaultLogLevel=warn",
             "-Dfile.encoding=UTF-8", "-cp", os.pathsep.join([classes, *jars]), "ReadFixture", table],
        ]
        for cmd in commands:
            log.write(("$ " + subprocess.list2cmdline(list(map(str, cmd))) + "\n").encode())
            log.flush()
            result = subprocess.run(cmd, stdout=log, stderr=subprocess.STDOUT)
            log.write(f"exit={result.returncode}\n".encode())
            if result.returncode:
                return result.returncode
    return 0


if __name__ == "__main__":
    sys.exit(main())
