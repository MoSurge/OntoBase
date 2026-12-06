"""Run the actual Rust RDF codecs, then an isolated standard reader (CPython 3.13, RDFLib 7.6)."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import urllib.request

HERE = Path(__file__).resolve().parent
ROOT = next(p for p in HERE.parents if (p / "crates/ontobase-cli-sdk").is_dir())
PREFLIGHT = HERE.parents[1] / "preflight"


def main():
    p = argparse.ArgumentParser(__doc__)
    p.add_argument("--reader-python", required=True, type=Path)
    p.add_argument("--scratch", type=Path, default=ROOT / "target/s14-product/formats")
    p.add_argument("--fetch", action="store_true")
    args = p.parse_args()
    scratch = args.scratch.resolve()
    scratch.mkdir(parents=True, exist_ok=True)
    source = scratch / "src"
    source.mkdir(exist_ok=True)
    (source / "lib.rs").write_text('#[path=' + json.dumps(str(ROOT / "crates/ontobase-cli-sdk/src/rdf/mod.rs").replace("\\", "/")) + ']\npub mod rdf;\n', encoding="utf8")
    shutil.copyfile(HERE / "codec.rs", source / "main.rs")
    deps = "\n".join(f'{name} = {{ path = {json.dumps((ROOT / "crates" / name).as_posix())} }}' for name in ("ontobase-id", "ontobase-traits"))
    (scratch / "Cargo.toml").write_text('[package]\nname="ontobase-rdf-component-probe"\nversion="0.0.0"\nedition="2024"\nrust-version="1.90"\n[workspace]\n[dependencies]\nblake3="*"\nserde={version="*",features=["derive"]}\nserde_json="*"\nthiserror="*"\n' + deps + "\n", encoding="utf8")
    shutil.copyfile(ROOT / "Cargo.lock", scratch / "Cargo.lock")
    env = dict(os.environ, CARGO_TARGET_DIR=str(scratch / "build"), CARGO_INCREMENTAL="0")
    cargo = ["cargo", "+1.90.0"]
    subprocess.run([*cargo, "metadata", "--offline", "--format-version", "1"], cwd=scratch, env=env, check=True, stdout=subprocess.DEVNULL)
    subprocess.run([*cargo, "build", "--offline", "--locked", "--release"], cwd=scratch, env=env, check=True)
    corpus = json.loads((PREFLIGHT / "w3c-corpus.json").read_text(encoding="utf8"))
    upstream = scratch / "upstream"
    upstream.mkdir(exist_ok=True)
    for case in corpus["cases"]:
        for name in ("input", "upstream_expected"):
            if record := case.get(name):
                path = upstream / Path(record["path"]).name
                if args.fetch and not path.exists():
                    with urllib.request.urlopen(record["raw_url"], timeout=45) as r:
                        path.write_bytes(r.read())
                assert hashlib.sha256(path.read_bytes()).hexdigest() == record["sha256"], path
    binary = scratch / "build/release" / ("ontobase-rdf-component-probe" + (".exe" if os.name == "nt" else ""))
    with tempfile.TemporaryDirectory() as wd:
        subprocess.run([str(args.reader_python.absolute()), "-I", "-B", str(HERE / "reader.py"), str(binary), str(scratch), str(PREFLIGHT)], cwd=wd, env={k:v for k,v in os.environ.items() if k != "PYTHONPATH"}, check=True)


if __name__ == "__main__":
    main()
