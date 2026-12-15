"""C2 point projection and privileged 50,000-row deadline control."""
import argparse,runpy,sys
from d2 import *

def go():
    parser=argparse.ArgumentParser()
    parser.add_argument('arm',choices=['old','off','projection','stress','global'])
    a=parser.parse_args()
    work=ROOT/'target/s16-tmp'/('c2-'+a.arm)
    work.mkdir(parents=True,exist_ok=True)
    exe,hashes=driver(a.arm=='old',HERE/'c2.rs',work)
    dest=HERE/'c2'
    dest.mkdir(exist_ok=True)
    def out(*args):
        return subprocess.check_output([exe,*map(str,args)],cwd=work).decode('utf8')
    files={}
    if a.arm in ('stress','global'):
        if not (work/'db').exists():
            v=json.loads(out('seed',work/'db',45000,5000))
            assert v['scope_counts_low_priv']==[5000,50000]
            print(v,flush=True)
    else:
        s=ARC/'baremetal-stage1/c2/c2rdf_fixture.py'
        f=runpy.run_path(str(s))
        f['prepare'](work)
        (work/'schema.json').write_text(json.dumps(f['SCHEMA']))
        anchors=[x for x in f['cohort']() if all(len(f['oracle'](x,'point',t))==1 for t in (6,10))]
        assert len(anchors)>=120
        (work/'points.json').write_text(json.dumps([f['query'](x,'point','static','ontobase') for x in anchors[:120]]))
        files={p.name:hashlib.sha256(p.read_bytes()).hexdigest() for p in [s,work/'default.ttl',work/'private.ttl',work/'points.json']}
    result=dict(hashes=hashes,arm=a.arm,files=files,rows=[])
    proc=subprocess.Popen([exe,a.arm,work/'db'],cwd=work,stdout=subprocess.PIPE,text=True)
    for line in proc.stdout:
        row=json.loads(line)
        result['rows'].append(row)
        print(row['op'],row['at'],row['hits_fills'],row['cold_ns'],sorted(row['ns'])[49],flush=True)
        (dest/(a.arm+'.json')).write_text(json.dumps(result)+'\n')
    assert proc.wait()==0
    assert len(result['rows'])==(6 if a.arm=='stress' else 2)
if __name__=='__main__':go()
