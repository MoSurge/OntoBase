"""Git object-level checks against the phase-zero tree, independent of Cargo caches."""
from pathlib import Path
import json, re, subprocess, sys, tomllib
HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[4]
BASE = '6db40c28d4c9ad368fc44877f1f4054bd9d2bfdf'
LOCK = '8289dfee070ba692111926e8c0a800c5bd8657b6'

def git(*args):
    return subprocess.check_output(['git',*args], cwd=ROOT).decode('utf-8')

def packages(ref):
    return tomllib.loads(git('show',ref+':Cargo.lock'))['package']

def scan(rev):
    rev=git('rev-parse',rev+'^{commit}').strip()
    assert not git('diff','--name-only',BASE,rev,'--','deny.toml','.github')
    locked=packages(rev)
    old=packages(BASE)
    external=lambda pkgs:[p for p in pkgs if 'source' in p]
    assert external(locked)==external(old) and len(external(locked))==421
    keys=lambda rows:{tuple(p[x] for x in ('name','version','source','checksum')) for p in external(rows)}
    assert keys(locked)==keys(packages(LOCK))
    members=[p for p in locked if 'source' not in p]
    version=tomllib.loads(git('show',rev+':Cargo.toml'))['workspace']['package']['version']
    assert len(members)==12 and all(p['version']==version for p in members)
    assert tomllib.loads(git('show',rev+':crates/ontobase-python/pyproject.toml'))['project']['version']==version
    files={}
    failures=[]
    changes=git('diff','--no-ext-diff','--no-renames','-U0',BASE,rev,'--','crates/*/src/*.rs')
    for line in changes.splitlines():
        if line.startswith('+++ b/'):
            filename=line[6:]
            path=Path(filename)
            omit=path.name=='tests.rs' or 'tests' in path.parts
            if not omit:
                files[filename]=0
                if filename=='crates/ontobase-query/src/session/cache.rs':
                    code=git('show',rev+':'+filename)
                    stop=code[:code.index('#[cfg(test)]\nmod tests {')].count('\n')+1
                else:
                    stop=sys.maxsize
        elif line.startswith('@@ '):
            n=int(re.search(r'\+(\d+)',line)[1])
        elif line.startswith('+') and not line.startswith('+++ '):
            if not omit and n<stop:
                files[filename]+=1
                if re.search(r'\bunsafe\b|\.\s*(?:unwrap|expect)\s*\(',line):
                    failures.append([filename,n,line])
            n+=1
    assert len(files)>20 and not failures,failures
    return dict(source=rev,baseline=BASE,version=version,workspace=len(members),registry=421,external_change=0,
                deny_change=0,workflow_change=0,production_added_lines=files,unsafe_unwrap_expect=failures)

def dco(head):
    git('merge-base','--is-ancestor',BASE,head)
    commits=git('rev-list','--reverse',BASE+'..'+head).splitlines()
    assert commits
    for c in commits:
        identity=git('show','-s','--format=%an <%ae>',c).strip()
        trailers=git('show','-s','--format=%(trailers:key=Signed-off-by,valueonly)',c)
        assert identity in [s.strip() for s in trailers.splitlines()],c
    return commits

if __name__=='__main__':
    assert __debug__
    d=scan(sys.argv[1])
    print(d['source'],d['version'],d['registry'],len(dco(d['source'])),d['unsafe_unwrap_expect'])
    if '--record' in sys.argv:
        (HERE/'audit.json').write_text(json.dumps(d,indent=2)+'\n',encoding='utf-8')
