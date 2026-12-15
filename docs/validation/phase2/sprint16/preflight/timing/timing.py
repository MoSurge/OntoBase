"""Local, offline diagnostic using prebuilt release rlibs. Writes only to a new scratch directory."""
import argparse, json, os, platform, runpy, subprocess, hashlib, sys
from pathlib import Path

def fingerprint(p):
    return hashlib.sha256(p.read_bytes()).hexdigest()

def go():
    parser = argparse.ArgumentParser()
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--archive',type=Path,default=Path('../Archive/OntoBase-paper-experiments'))
    a=parser.parse_args()
    if not __debug__:
        parser.error('assertions must be enabled')
    root=Path.cwd()
    w=a.scratch.resolve()
    assert w.parent==(root/'target').resolve() and w.name.startswith('s16-')
    w.mkdir(exist_ok=False)
    env=dict(os.environ,TMP=str(w),TEMP=str(w),TMPDIR=str(w))
    arc=a.archive.resolve()
    d=arc/'exp-d/target/release/deps'
    s=arc/'baremetal-stage1'
    env['D2_READ']=str(s/'d/src/read.rs')
    assert fingerprint(Path(env['D2_READ']))=='eb092d66e9f5d1cdf6425eada45eb2550dd2b93b9847402db02e710eb5add733'
    expected=json.loads(Path(__file__).with_name('timing.json').read_bytes())
    assert fingerprint(s/'c2/c2rdf_fixture.py')==expected['files']['c2rdf_fixture.py']
    f=runpy.run_path(str(s/'c2/c2rdf_fixture.py'))
    f['prepare'](w)
    (w/'schema.json').write_text(json.dumps(f['SCHEMA']))
    anchor=f['cohort']()[721]
    assert all(len(f['oracle'](anchor,'point',t))==1 for t in (6,10))
    (w/'point.rq').write_text(f['query'](anchor,'point','static','ontobase'))
    for name in ('point.rq','schema.json','default.ttl','private.ttl'):
        assert fingerprint(w/name)==expected['files'][name]
    def call(*args):
        return subprocess.check_output(args,cwd=w,env=env,text=True).strip()
    rs=Path(__file__).resolve().with_name('timing.rs')
    tool=['rustc','+1.90.0']
    options=['--edition=2024','-C','opt-level=3','-C','debug-assertions=no','--crate-name','timing','-L',f'dependency={d}']
    for out in sorted((d.parent/'build').glob('*/output')):
        for line in out.read_text(encoding='utf8').splitlines():
            if line.startswith('cargo:rustc-link-search=native='):
                options+=['-L',line.split('=',1)[1]]
    deps={}
    for k in ['ontobase_cli_sdk','ontobase_id','ontobase_metamodel','ontobase_query','ontobase_traits','serde_json','futures_util','tokio']:
        p,=d.glob('lib'+k+'-*.rlib')
        options+=['--extern',k+'='+str(p)]
        deps[p.name]=fingerprint(p)
    assert deps==expected['dependencies']
    print(call(*tool,*options,rs,'-o',w/'timing.exe'))
    observations=dict(rustc=call(*tool,'-vV'),cpu=platform.processor(),platform=platform.platform(),
        python=sys.version,dependencies=deps,seed=42,files={p.name:fingerprint(p) for p in [rs,w/'schema.json',w/'default.ttl',w/'private.ttl',w/'point.rq',s/'d/src/read.rs',s/'c2/c2rdf_fixture.py']})
    exe=w/'timing.exe'
    samples={}
    for label,hidden in [('d2-0',0),('d2-90',1080),('c2',None)]:
        if hidden is not None:
            seed=json.loads(call(exe,'seed',label,str(hidden),'120'))
            assert seed['scope_counts_low_priv']==[120,120+hidden]
            env['D2_ANCHOR']=seed['anchor']
        out=call(exe,label,label)
        for line in out.splitlines():
            row=json.loads(line)
            v=row['measurement']
            name=label+'-t'+str(v['point'])
            samples.setdefault(name,[]).append(row)
    summary={}
    for k,rows in samples.items():
        assert len(rows)==12 and [r['iteration'] for r in rows]==list(range(12))
        agg={}
        for r in rows[2:]:
            m=r['measurement']
            nums={n:v for n,v in m.items() if n.endswith('_ns')}
            for p in m['projection']:
                for field in ('ns','drop_ns'):
                    nums[f"projection_{p['p']}_{field}"]=p[field]
            for n,v in nums.items():agg.setdefault(n,[]).append(v)
        summary[k]={n:[sorted(vals)[j]/1e6 for j in (4,9)] for n,vals in agg.items()}
        print(k,summary[k],rows[2]['measurement']['projection'],flush=True)
    observations.update(warmup=2,measured=10,p50_p95_ms=summary,samples=samples)
    (w/'timing.json').write_text(json.dumps(observations,indent=1)+'\n',encoding='utf8',newline='\n')
if __name__=='__main__':go()
