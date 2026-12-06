"""Build the same trusted fixture adapter against each dependency tree."""
import argparse
from pathlib import Path
import os
import shutil
import sys
import runpy
import json
import subprocess
HERE=Path(__file__).resolve().parent
lib=runpy.run_path(str(HERE/"consumer.py"))
def main():
    p=argparse.ArgumentParser()
    p.add_argument("--frozen",type=Path,required=True)
    p.add_argument("--work",type=Path,required=True)
    p.add_argument("--target-dir",type=Path,required=True)
    p.add_argument("--logs",type=Path,required=True)
    p.add_argument("--version",choices=("old","candidate"),required=True)
    a=p.parse_args()
    root=lib["ROOT"] if a.version=="candidate" else a.frozen.resolve()
    work=a.work.resolve()/a.version
    (work/"src").mkdir(parents=True,exist_ok=True)
    a.logs.mkdir(parents=True,exist_ok=True)
    os.environ.update(CARGO_TARGET_DIR=str(a.target_dir.resolve()),CARGO_INCREMENTAL="0",CARGO_PROFILE_DEV_DEBUG="0")
    manifest=lib["manifest"](root).replace('name="frozen-consumer"','name="upgrade-fixture-host"')
    manifest+='ontobase-cli-sdk={path='+json.dumps(str(root/'crates/ontobase-cli-sdk'))+'}\n'
    manifest+='parquet={version="=58.4.2",default-features=false,features=["arrow"]}\n'
    manifest+='parquet-variant={version="=58.4.2",default-features=false}\narrow-array="58.4.2"\n'
    (work/"Cargo.toml").write_text(manifest,encoding="utf8")
    shutil.copyfile(root/"Cargo.lock",work/"Cargo.lock")
    shutil.copyfile(HERE/"fixture_host.rs",work/"src/main.rs")
    lib["run"](["cargo","+1.90.0","build","--offline","--manifest-path",work/"Cargo.toml"],a.logs.resolve()/f"host-{a.version}.txt")
    binary="upgrade-fixture-host"+(".exe" if os.name=="nt" else "")
    shutil.copyfile(a.target_dir.resolve()/"debug"/binary,work/binary)
    (work/binary).chmod(0o755)
if __name__=="__main__":
    main()
