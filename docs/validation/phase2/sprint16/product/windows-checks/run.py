"""Rust CLI + complete Windows wheel evidence. Run under the pinned release tools environment."""
import argparse
import base64
import csv
import hashlib
import importlib.metadata as metadata
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[6]
MINORS = tuple(f"3.{i}" for i in range(11, 16))


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def audit_record(wheel):
    with zipfile.ZipFile(wheel) as z:
        names = [x.filename for x in z.infolist() if not x.is_dir()]
        assert len(set(names)) == len(names)
        assert "ontobase/py.typed" in names and "ontobase/_native.pyi" in names
        assert any(name.startswith("ontobase/_native") and name.endswith(".pyd") for name in names)
        [record] = [n for n in names if n.endswith(".dist-info/RECORD")]
        rows = list(csv.reader(io.StringIO(z.read(record).decode("utf8"))))
        assert sorted(r[0] for r in rows) == sorted(names)
        for name, hash_tag, size in rows:
            if name == record:
                assert not hash_tag and not size
                continue
            data = z.read(name)
            sha = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).decode("ascii").rstrip("=")
            assert hash_tag == "sha256=" + sha and len(data) == int(size)
        return len(names) - 1


def main(args):
    assert os.name == "nt" and __debug__
    scratch = Path(tempfile.gettempdir()).resolve()
    assert not scratch.is_relative_to(ROOT)
    cli, wheel = args.cli.resolve(), args.wheel.resolve()
    versions = json.loads(args.interpreters.read_bytes())
    assert set(versions) == set(MINORS)
    version = tomllib.loads((ROOT/"Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    pypi = tomllib.loads((ROOT/"crates/ontobase-python/pyproject.toml").read_text(encoding="utf-8"))
    assert pypi["project"]["version"] == version
    assert cli.name == "ontobase.exe" and wheel.name == f"ontobase-{version}-cp310-abi3-win_amd64.whl"
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    results = dict(version=version, candidate=True, profile="release", platform="win_amd64", checks={},
                   tools={name:metadata.version(name) for name in ("twine","mypy","readme-renderer")},
                   artifacts={p.name:dict(bytes=p.stat().st_size,sha256=digest(p)) for p in (cli,wheel)},
                   record_checked=audit_record(wheel))
    results["matrix_sha256"] = digest(ROOT/"quickstart/wheel_matrix.py")
    assert results["tools"] == {"twine":"7.0.0","mypy":"2.4.1","readme-renderer":"44.0"}
    print(json.dumps(results),flush=True)
    for label, command in [
        ("twine", ["-m","twine","check","--strict",wheel]),
        ("readme",[ROOT/"release/check_pypi_readme.py",wheel]),
        *[(f"cp{v}", [ROOT/"quickstart/wheel_matrix.py","--python",versions[v],"--minor",v,
                        "--version",version,"--cli",cli,"--wheel",wheel,"--typing","--w3c",
                        "--output",output/f"cp{v}.txt"]) for v in MINORS]
    ]:
        print(label,flush=True)
        log = output/(label+".txt")
        proc = subprocess.run([sys.executable,"-B",*command], stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT,text=True,encoding="utf-8",errors="replace")
        results["checks"][label] = proc.returncode
        if proc.returncode:
            print(proc.stdout[-3000:])
            proc.check_returncode()
        text = log.read_text(encoding="utf-8") if label.startswith("cp") else proc.stdout
        if label.startswith("cp"):
            assert text.rstrip().endswith("cell_exit=0")
            assert "package/native/metadata/build: " + " ".join([version]*4) in text
            assert "positive " in text and "negative " in text and "w3c.py" in text
            for entry in results["artifacts"].values():
                assert "sha256=" + entry["sha256"] in text
        for raw, replace in ((scratch,"<temp>"),(ROOT,"<checkout>"),(Path.home(),"<home>")):
            for path in (str(raw), raw.as_posix(), str(raw).replace("\\","\\\\")):
                text = re.sub(re.escape(path), replace, text, flags=re.IGNORECASE)
        clean = "\n".join(line.rstrip() for line in text.strip().splitlines())
        log.write_text(clean+f"\nexit={proc.returncode}\n",encoding="utf-8",newline="\n")
    for file in (cli,wheel):
        assert digest(file) == results["artifacts"][file.name]["sha256"]
    (output/"checks.json").write_text(json.dumps(results,indent=2)+"\n",encoding="utf-8")
    print("5/5 CPython cells, typing, W3C, four versions, twine, README, RECORD and both digests verified.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("cli","wheel","interpreters","output"):
        parser.add_argument("--"+arg,type=Path,required=True)
    main(parser.parse_args())
