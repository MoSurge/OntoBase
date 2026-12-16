"""Audit the approved ADR-023 inventory. Reuse the historical syn extractor verbatim."""
import collections, json, os, runpy, shutil, subprocess, sys, tempfile, tomllib
from pathlib import Path
HERE=Path(__file__).resolve().parent
ROOT=HERE.parents[4]
BASE=HERE.parents[1]/'sprint15/preflight/traits'
def git(*args):
    return subprocess.check_output(['git',*args],cwd=ROOT)
def main():
    assert __debug__
    rev=git('rev-parse',sys.argv[1]+'^{commit}').decode().strip()
    old=json.loads((BASE/'inventory.json').read_bytes())
    inv=runpy.run_path(str(BASE/'inventory.py'))
    inv['REVISIONS']['candidate']=rev
    inv['REVISIONS']['v0.3.1']='8f1efe0be15ce6672d6c325d45fa3e5b686abf43'
    scratch=ROOT/'target/s16-tmp/freeze'
    scratch.mkdir(exist_ok=True,parents=True)
    with tempfile.TemporaryDirectory(dir=scratch) as d:
        pack=Path(d)
        (pack/'src').mkdir()
        shutil.copyfile(BASE/'extract.rs',pack/'src/main.rs')
        (pack/'Cargo.lock').write_bytes(git('show',rev+':Cargo.lock'))
        (pack/'Cargo.toml').write_text("""[workspace]
[package]
name="s16-inventory"
version="0.0.0"
edition="2024"
[dependencies]
syn={version="=2.0.119",features=["full"]}
quote="=1.0.47"
serde_json="=1.0.157"
proc-macro2={version="=1.0.107",features=["span-locations"]}
""")
        env=dict(os.environ,CARGO_TARGET_DIR=str(scratch/'build'))
        subprocess.run(['cargo','+1.90.0','build','--offline'],check=True,cwd=pack,env=env)
        tool=scratch/'build/debug'/('s16-inventory.exe' if os.name=='nt' else 's16-inventory')
        registry=lambda raw:{(p['name'],p['version'],p['source'],p['checksum']) for p in tomllib.loads(raw.decode())['package'] if 'source' in p}
        locked=registry(git('show',rev+':Cargo.lock'))
        assert registry((pack/'Cargo.lock').read_bytes())<=locked
        assert len(locked)==421 and locked==registry(git('show','8289dfee:Cargo.lock'))
        assert not git('diff','8289dfee',rev,'--','deny.toml')
        trees={k:inv['main_items'](v) for k,v in inv['trees'](pack,tool).items()}
    current=trees['candidate']
    methods=lambda items:{n+'.'+m['name']:(m['signature'],m['body']) for n,t in items.items() if t['kind']=='trait' for m in t['details']['methods']}
    actual=methods(current)
    frozen={v['path']:v for v in old['items']}
    sizes={}
    for name,items in [('ADR-023',frozen),('v0.2',trees['v0.2']),('v0.3.1',trees['v0.3.1'])]:
        pairs=methods(items)
        assert all(actual[k]==v for k,v in pairs.items()),name
        sizes[name]=len(pairs)
        if name!='v0.2':
            for key,record in items.items():
                assert record['kind']==current[key]['kind']
                for k,v in record['details'].items():
                    if k!='methods': assert v==current[key]['details'][k],(name,key,k)
    assert sizes=={'ADR-023':122,'v0.2':110,'v0.3.1':126},sizes
    extra=actual.keys()-methods(trees['v0.3.1']).keys()
    assert extra=={'QueryEntailment.authorized_pin_v1'}
    assert actual[next(iter(extra))][1].replace(' ','')=='{None}'
    counts=collections.Counter(r['kind'] for r in frozen.values())
    builder=len(current['runtime::OntoBaseBuilder']['details']['fields'])
    assert builder==6
    data=dict(candidate=rev,registry=len(locked),frozen=counts,methods=sizes,builder_fields=builder,additional={k:actual[k] for k in extra},changed=[],deny_diff=False)
    print(data)
    (HERE/'freeze.json').write_text(json.dumps(data,indent=2)+'\n')
if __name__=='__main__':main()
