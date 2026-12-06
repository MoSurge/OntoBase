"""Run U1鈥揢6 with release-tag source consumers, verified artifacts and isolated databases."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

HERE=Path(__file__).resolve().parent
ROOT=HERE.parents[5]


def sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f,"sha256").hexdigest()


def save(path,value):
    path.write_text(json.dumps(value,indent=2,sort_keys=True)+"\n",encoding="utf8")


def checked(argv,cwd,log,env):
    start=time.monotonic()
    p=subprocess.run(argv,cwd=cwd,env=env,text=True,encoding="utf8",errors="replace",stdout=subprocess.PIPE,stderr=subprocess.STDOUT)
    text=f"$ {subprocess.list2cmdline(list(map(str,argv)))}\n{p.stdout}\nexit_code={p.returncode} seconds={time.monotonic()-start:.3f}\n"
    with log.open("a",encoding="utf8") as out:
        out.write(text)
    if p.returncode:
        print(text,flush=True)
        p.check_returncode()


def inventory(folder):
    return {f.relative_to(folder).as_posix():sha(f) for f in sorted(folder.rglob("*")) if f.is_file()}


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("mode",choices=("prepare","candidate"))
    for name in ("frozen","work","logs","host"):
        p.add_argument("--"+name,required=True,type=Path)
    p.add_argument("--cli",type=Path)
    p.add_argument("--wheel",type=Path)
    p.add_argument("--dist",type=Path,default=ROOT/"dist/v0.2")
    a=p.parse_args()
    work,logs,old_fixture,host=a.work.resolve(),a.logs.resolve(),a.frozen.resolve(),a.host.resolve(strict=True)
    work.mkdir(parents=True,exist_ok=True);logs.mkdir(parents=True,exist_ok=True)
    manifest=json.loads((ROOT/"release/v0.2/manifest.json").read_bytes())
    verified={}
    for entry in manifest["artifacts"]:
        file=a.dist/entry["name"]
        observed={"bytes":file.stat().st_size,"sha256":sha(file)}
        assert all(entry[k]==v for k,v in observed.items())
        verified[file.name]=observed
    assert len(verified)==4
    save(logs/"release-inputs.json",verified)
    platform={"win32":"windows-x86_64","linux":"linux-x86_64"}[sys.platform]
    items={v["kind"]:(a.dist/v["name"]).resolve(strict=True) for v in manifest["artifacts"] if v["platform"]==platform}
    wheel=(a.wheel.resolve(strict=True) if a.wheel else items["wheel"])
    cli=(a.cli.resolve(strict=True) if a.cli else items["cli"])
    if a.mode=="candidate":
        if not a.cli or not a.wheel or sha(wheel)==sha(items["wheel"]):
            raise ValueError("candidate requires a separately built CLI and engine wheel")
    log=logs/(a.mode+".txt")
    log.write_text("",encoding="utf8")
    base=tempfile.gettempdir()
    if os.name=="nt" and not base.startswith("\\\\?"):
        base="\\\\?\\"+base
    with tempfile.TemporaryDirectory(prefix="u",dir=base) as tmp:
        ext=Path(tmp).resolve()
        assert not ext.is_relative_to(ROOT)
        env={k:v for k,v in os.environ.items() if k not in ("PYTHONPATH","PYTHONHOME","VIRTUAL_ENV")}
        env.update(TEMP=base,TMP=base,TMPDIR=base,PYTHONNOUSERSITE="1",PIP_CONFIG_FILE=os.devnull,PIP_DISABLE_PIP_VERSION_CHECK="1")
        checked([sys.executable,"-I","-m","venv","--without-pip",ext/"env"],ext,log,env)
        py=ext/"env"/("Scripts/python.exe" if os.name=="nt" else "bin/python")
        checked([sys.executable,"-m","pip","--python",py,"install","--no-deps","--no-index","--no-cache-dir",wheel],ext,log,env)
        fixtures=ext/"frozen-fixtures"
        for path in ("quickstart/phase1.py","quickstart/scenario.py","crates/ontobase-runtime/tests/chk08/ontology.json","crates/ontobase-cli-sdk/tests/fixtures/receipt.wasm"):
            (fixtures/path).parent.mkdir(parents=True,exist_ok=True)
            shutil.copyfile(old_fixture/path,fixtures/path)
        worker=ext/"workload.py";shutil.copyfile(HERE/"workload.py",worker)
        exe=ext/cli.name;shutil.copyfile(cli,exe);exe.chmod(0o755)
        def launch(stage,case,out):
            checked([py,"-I",worker,stage,"--frozen",fixtures,"--host",host,"--cli",exe,"--root",case,
                     "--out",out,"--metadata",work/"fixture.json"],ext,log,env)
        source=work/"source"
        # Iceberg standard metadata contains absolute local file URIs. Reopen
        # each byte-exact native copy at the original mount point. Bundle
        # restores below deliberately use a different path.
        mount=work/"mounted"
        if mount.exists():
            raise FileExistsError(f"stale fixture mount, use a clean work directory: {mount}")
        if a.mode=="prepare":
            if not source.exists():
                fresh=mount
                launch("seed",fresh,work/"fixture.json")
                shutil.copytree(fresh,source)
                shutil.rmtree(fresh)
                save(work/"source-sha256.json",inventory(source))
            assert inventory(source)==json.loads((work/"source-sha256.json").read_text())
            shutil.copyfile(work/"fixture.json",logs/"source-epochs.json")
            shutil.copyfile(work/"source-sha256.json",logs/"source-files.json")
        else:
            assert inventory(source)==json.loads((work/"source-sha256.json").read_text())
        for stage in ("read","restored"):
            case=mount if stage=="read" else ext/stage
            if stage=="read":
                shutil.copytree(source,case)
            else:
                case.mkdir()
                # Only the two bundles are mounted. The original store, WAL, raw
                # spool and registered Wasm module directory are absent here.
                for name in ("archive","action-archive"):
                    shutil.copytree(source/name,case/name)
            file=logs/f"{a.mode}-{stage}.json"
            try:
                launch(stage,case,file)
            finally:
                shutil.rmtree(case)
            if a.mode=="candidate":
                old=json.loads((logs/f"prepare-{stage}.json").read_bytes())
                new=json.loads(file.read_bytes())
                assert old.keys()==new.keys()
                differences=[key for key in old if new[key]!=old[key]]
                if differences:
                    raise AssertionError(f"old/candidate inequality {stage}: {differences}")
                result=f"{stage} endpoints={len(old)} differences=0"
                with log.open("a",encoding="utf8") as fh: print(result,file=fh)
                print(result,flush=True)
        direct=json.loads((logs/f"{a.mode}-read.json").read_bytes())
        restored=json.loads((logs/f"{a.mode}-restored.json").read_bytes())
        for key in restored:
            if key!="U6_bad" and restored[key]!=direct[key]:
                raise AssertionError("source/restored inequality: "+key)
        if a.mode=="candidate":
            summary={
                "platform":platform,"candidate_cli_sha256":sha(cli),"candidate_wheel_sha256":sha(wheel),
                "release_artifacts":len(verified),"remote_source_git": "74bec2106c424a88a1480461eda89e91329d3431",
                "old_database_files":len(inventory(source)),
                "old_candidate_differences":{"read":0,"restored":0},
                "compared_observables":{"read":len(direct),"restored":len(restored)},
                "U1":{"point_and_history_dialect_pairs":len(direct["U1_public_temporal"]),
                      "fork_and_tenant_controls":2,"modalities":2},
                "U2":{"authority_time_cells_before_after_seal":len(direct["U2"])+len(direct["U2_sealed"]),
                      "cycle_cuts":len(direct["U2_cycle"]),"root_withdrawal_copies":2},
                "U3":{"memory_tiers":3,"event_samples":18,"checkpoint_replays":1,
                      "source_transitions":json.loads((work/"fixture.json").read_bytes())["transitions"]},
                "U4":{"authorized_tables":direct["U4"]["tables"],"portable_digests":len(direct["U4"]["files"]),
                      "variant_rows":{k:len(v) for k,v in direct["U4"]["decoded_variants"].items()}},
                "U5":direct["U5"],"U6":restored["U6_bad"],"exit_code":0
            }
            save(logs/"old-candidate.json",summary)
        result=f"groups=U1..U6 platform={platform} mode={a.mode} asset_checksums=4 exit=0"
        with log.open("a",encoding="utf8") as fh: print(result,file=fh)
        print(result,flush=True)


if __name__=="__main__":
    if not __debug__:raise RuntimeError("assertions must be enabled")
    main()
