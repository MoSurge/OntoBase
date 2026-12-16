"""Read-only content and metadata fingerprint. Run from repository root with python -B."""
import hashlib, json, os, runpy, stat, sys
from pathlib import Path

def digest(b):
    return hashlib.sha256(b).hexdigest()

def inv(p):
    assert p.is_dir() and not p.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT
    def fail(error):
        raise error
    rows = []
    for base, dirs, files in os.walk(p, onerror=fail):
        for n in dirs+files:
            item = Path(base)/n
            st = item.lstat()
            assert not st.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT
            if n in dirs:
                continue
            with item.open('rb') as f:
                h = hashlib.file_digest(f,'sha256').hexdigest()
            rows.append([item.relative_to(p).as_posix(),st.st_size,st.st_mtime_ns,h])
    return dict(files=len(rows),bytes=sum(x[1] for x in rows),
                sha256=digest(json.dumps(sorted(rows),separators=(',',':')).encode()))

def check():
    u = Path.cwd()
    arc = u.parent/'Archive'
    assets = arc/'OntoBase-paper-assets'
    experiments = arc/'OntoBase-paper-experiments'
    dirs = [assets/'sprint10',assets/'sprint15-qa',u/'target/phase1',u/'target/s12-fixtures',
            u/'target/release',u/'dist/v0.2',u/'dist/v0.3',experiments/'baremetal-stage1',experiments/'baremetal-stage2']
    summary = {p.relative_to(u.parent).as_posix():inv(p) for p in dirs}
    old = json.loads((dirs[-1]/'local-after.json').read_bytes())
    assert all({**summary[p.relative_to(u.parent).as_posix()],'path':str(p)}==entry
               for p,entry in zip(dirs[:7],old['assets'],strict=True))
    inventory = runpy.run_path(str(u/'docs/validation/phase2/sprint15/product/frozen_sprint10.py'))['inventory']
    frozen = inventory(u/'target/phase1/sprint10')
    h = digest((json.dumps(frozen,indent=2,sort_keys=True)+'\n').encode())
    assert h==old['sprint10']=='03f2e95f3a38666b016fdaf816bdbf5e4fe084b17dfac9575e3f66f303211485'
    assert sum(v['type']=='file' for v in frozen.values())==38
    return {'trees':summary,'sprint10':h}
if __name__=='__main__':
    if not __debug__:
        raise SystemExit('do not disable assertions')
    report=check()
    if len(sys.argv)>1:
        assert report==json.loads(Path(sys.argv[1]).read_bytes())
    print(json.dumps(report,indent=2))
