"""Offline D2 same-driver replays. No writes outside the isolated build and evidence folders."""
import argparse,hashlib,json,os,subprocess
from pathlib import Path
from concurrent.futures import ThreadPoolExecutor
HERE=Path(__file__).resolve().parent
ROOT=HERE.parents[4]
ARC=ROOT.parent/'Archive/OntoBase-paper-experiments'
def driver(old,source,work):
    d=(ARC/'exp-d/target' if old else ROOT/'target/s16-build')/'release/deps'
    env=dict(os.environ,D2_READ=str(ARC/'baremetal-stage1/d/src/read.rs'),TEMP=str(work),TMP=str(work))
    assert hashlib.sha256(Path(env['D2_READ']).read_bytes()).hexdigest()=='eb092d66e9f5d1cdf6425eada45eb2550dd2b93b9847402db02e710eb5add733'
    opts=['rustc','+1.90.0','--edition=2024','-C','opt-level=3','-C','debug-assertions=no','-L',f'dependency={d}']
    if not old:opts.extend(['--cfg','sprint16'])
    exe=work/(source.stem+'.exe')
    for out in sorted((d.parent/'build').glob('*/output')):
        for line in out.read_text(encoding='utf8').splitlines():
            if line.startswith('cargo:rustc-link-search=native='):opts+=['-L',line.split('=',1)[1]]
    # Resolve the dependency closure using the CLI artifact's exact cargo fingerprints.
    cli=max(d.glob('libontobase_cli_sdk-*.rlib'),key=lambda p:p.stat().st_mtime_ns)
    roots=[d.parent/'.fingerprint'/('ontobase-cli-sdk-'+cli.stem.split('-')[-1])/'lib-ontobase_cli_sdk.json']
    deps={'ontobase_cli_sdk':cli}
    def visit(root):
        for _,name,_,hashcode in json.loads(root.read_bytes())['deps']:
            if name in deps:continue
            for f in d.glob(f"lib{name}-*.rlib"):
                candidate=next((d.parent/'.fingerprint').glob(f"*-{f.stem.split('-')[-1]}/lib-{name}"),None)
                if candidate and int.from_bytes(bytes.fromhex(candidate.read_text()),'little')==hashcode:
                    deps[name]=f
                    if name.startswith("ontobase_"): visit(candidate.with_suffix('.json'))
                    break
    if roots[0].exists(): visit(roots[0])
    hashes={}
    for k in ['ontobase_cli_sdk','ontobase_id','ontobase_metamodel','ontobase_query','ontobase_traits','serde_json','futures_util','tokio']:
        f=deps.get(k)
        if not f:f,=d.glob('lib'+k+'-*.rlib')
        opts+=['--extern',k+'='+str(f)]
        hashes[f.name]=hashlib.sha256(f.read_bytes()).hexdigest()
    subprocess.run(opts+[source,'-o',exe],cwd=work,env=env,check=True)
    return exe,hashes

def main():
    ap=argparse.ArgumentParser()
    ap.add_argument('arm',choices=['old','off','closure','projection'])
    ap.add_argument('--workers',type=int,default=3)
    ap.add_argument('--pairs',action='store_true')
    ap.add_argument('--repeat',action='store_true',help='reuse the same databases and rerun all measured requests')
    a=ap.parse_args()
    work=ROOT/'target/s16-tmp'/a.arm
    work.mkdir(parents=True,exist_ok=True)
    exe,hashes=driver(a.arm=='old',HERE/'d2.rs',work)
    dest=HERE/'d2'/a.arm
    dest.mkdir(exist_ok=True,parents=True)
    def run(*args):
        return json.loads(subprocess.check_output([exe,*map(str,args)],cwd=work))
    def one(h):
        path=work/f'h{h}'
        fn=dest/f'h{h}.json'
        if fn.exists() and path.exists():
            v=json.loads(fn.read_bytes())
            if not a.repeat:
                assert v['hashes']==hashes
                return
            seed=v['seed']
        else:
            seed=run("seed",path,h,120)
        assert seed['scope_counts_low_priv']==[120,h+120]
        rows=[]
        for mode in ['low_priv_authorized_domain','privileged_global','low_priv_global']:
            cell=run('measure',path,mode,a.arm)
            print(a.arm,h,mode,cell["hits_fills"],flush=True)
            rows.append(cell)
        fn.write_text(json.dumps(dict(hashes=hashes,workers=a.workers,seed=seed,rows=rows))+'\n',encoding='utf8')
    with ThreadPoolExecutor(a.workers) as pool:
        list(pool.map(one,[0,1080,40,120]))
    if a.pairs:
        cells=run('pairs',work/'h0','low_priv_authorized_domain',a.arm,work/'h1080')
        (dest/'pairs.json').write_text(json.dumps(cells)+'\n')
if __name__=='__main__':main()