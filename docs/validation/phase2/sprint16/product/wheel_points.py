"""Run -I -B with the installed wheel, using the archived C2 schedule and oracle."""
import sys, json, runpy, hashlib, time, tempfile, statistics
from pathlib import Path
import ontobase
from importlib.metadata import version
baseline = sys.argv[1:] == ['--baseline']
if baseline:
    assert version('ontobase')=='0.3.1' and not hasattr(ontobase,'__version__')
else:
    assert version('ontobase')==ontobase.__version__
from ontobase import OntoBase
HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[4]
src = ROOT.parent/'Archive/OntoBase-paper-experiments/baremetal-stage1/c2/c2rdf_fixture.py'
f = runpy.run_path(str(src))
assert Path(ontobase.__file__).resolve().is_relative_to(Path(sys.prefix).resolve())
report = dict(version=version('ontobase'), enabled=not baseline, fixture=hashlib.sha256(src.read_bytes()).hexdigest(), trials=[])
with tempfile.TemporaryDirectory() as w:
    d=Path(w)
    assert not d.is_relative_to(ROOT)
    f['prepare'](d)
    for ns in ('default','private'):
        with OntoBase.open(d/'db', namespace=ns) as db:
            if ns=='default':db.define_schema(f['SCHEMA'])
            r = db.snapshot().import_rdf((d/(ns+'.ttl')).read_bytes(),format='turtle',key='expc-42-'+ns)
            e = int(r['commit'])
            db.wait_entailed(e, timeout_ms=120000)
    for mode,at,view in [('static',6,'global'), ('temporal',10,'authorized_domain')]:
        for shape in f['SHAPES']:
            with OntoBase.open(d/'db',namespace='default',principal='reader') as db:
                if not baseline: db.enable_view_cache()
                snap=db.snapshot(commit=e,valid_at=at)
                samples=[]
                for slot,anchor,m,sh in [(-1,123,mode,shape),*f['schedule']()]:
                    if (m,sh)!=(mode,shape):continue
                    source=f['query'](anchor,shape,mode,'ontobase')
                    expected=f['oracle'](anchor,shape,at)
                    t=time.perf_counter_ns()
                    doc=snap.sparql(source,consistency_view=view)
                    rows=[r['bindings']['o']['iri'] for r in doc['rows']]
                    elapsed=time.perf_counter_ns()-t
                    assert rows==expected,(anchor,mode,shape,rows,expected)
                    samples.append([slot,anchor,rows,elapsed])
                assert len(samples)==121
                p50=statistics.median(s[3] for s in samples[21:])
                print(mode,shape,p50,'ns')
                report['trials'].append(dict(view=view,mode=mode,shape=shape,cold=1,warm=20,recorded=100,samples=samples,p50_ns=p50))
(HERE/'c2'/('wheel-old.json' if baseline else 'wheel.json')).write_text(json.dumps(report)+'\n')
