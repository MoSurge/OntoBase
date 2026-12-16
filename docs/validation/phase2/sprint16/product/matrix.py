"""Recount all denominators directly from the captured request timings."""
from pathlib import Path
import json, math, statistics, argparse
HERE=Path(__file__).resolve().parent

def load(p):
    return json.loads((HERE/p).read_bytes())

def stats(samples):
    values=sorted(samples)
    assert len(values)>=100 and min(values)>0
    return dict(n=len(values),p50_ms=statistics.median(values)/1e6,
                p95_ms=values[math.ceil(.95*len(values))-1]/1e6,p99_ms=values[math.ceil(.99*len(values))-1]/1e6)

def d2(arm):
    target=Path("d2")/arm
    by_hidden={}
    for h in (0,40,120,1080):
        item=load(target/f'h{h}.json')
        assert item['seed']['scope_counts_low_priv']==[120,120+h]
        modes={}
        for row in item['rows']:
            assert row['arm']==arm
            cells={}
            for cell in row['cells']:
                assert len(cell['warm'])==20 and len(cell['ns'])==100
                cells[cell['op']]=stats(cell['ns'])
            assert len(cells)==9
            pooled=stats([n for cell in row['cells'] for n in cell['ns']])
            modes[row['mode']]=dict(ops=cells,mixed=pooled,hits_fills=row['hits_fills'])
        assert len(modes)==3
        assert set(modes)=={'privileged_global','low_priv_global','low_priv_authorized_domain'}
        if arm in ('closure','projection'):
            for mode in ('privileged_global','low_priv_global'):
                assert modes[mode]['hits_fills']==[0,0]
            assert modes['low_priv_authorized_domain']['hits_fills']==([719,1] if arm=='closure' else [1078,2])
        by_hidden[str(h)]=modes
    pairs=load(target/'pairs.json')
    assert len(pairs['cells'])==9 and pairs['arm']==arm and pairs['mode']=='low_priv_authorized_domain'
    for c in pairs['cells']:
        assert len(c['ns'])==100 and len(c['warm'])==20
    a,b=zip(*(pair for cell in pairs['cells'] for pair in cell['ns']))
    assert len(a)==len(b)==900
    return dict(cells=108,per_hidden=by_hidden,ab_ba=[stats(a),stats(b)],
        signed_delta_ms=statistics.median(y-x for x,y in zip(a,b))/1e6)

def main():
    result={}
    for arm in ['old','off','closure','projection']:
        if (HERE/'d2'/arm/'pairs.json').exists():
            r=d2(arm)
            result[arm]=r
            print(arm,[round(v['low_priv_authorized_domain']['mixed']['p50_ms'],5) for v in r['per_hidden'].values()],
                  [round(t['p50_ms'],5) for t in r['ab_ba']])
    assert len(result)==4
    for item in result['projection']['per_hidden'].values():
        domain=item['low_priv_authorized_domain']
        assert domain['mixed']['p50_ms'] < 1 and domain['hits_fills'][0] >= 1078
    assert all(p['p50_ms']<1 for p in result['projection']['ab_ba'])
    c2={}
    for arm in ['old','off','projection','stress','global']:
        rows=load('c2/'+arm+'.json')['rows']
        assert len(rows)==(6 if arm=='stress' else 2)
        for row in rows:
            assert len(row['warm'])==20 and len(row['ns'])==100 and row['rows_per_query']==1
            if arm=='stress':
                assert row['tiny_timeout_checked'] and row['hits_fills'][0]>=119
            if arm=='global': assert row['hits_fills']==[0,0] and row['tiny_timeout_checked']
            key=f"{arm}/{row['at']}/{row['op']}/{row['requested_seconds']}"
            c2[key]=dict(**stats(row['ns']),first_ms=row['cold_ns']/1e6,hits_fills=row['hits_fills'])
    assert len(c2)==14
    old=load('c2/wheel-old.json')
    updated=load('c2/wheel.json')
    assert old['fixture']==updated['fixture'] and old['version']=='0.3.1'
    for baseline,current in zip(old['trials'],updated['trials'],strict=True):
        assert [s[:-1] for s in baseline['samples']]==[s[:-1] for s in current['samples']]
        for arm,r in [('wheel-old',baseline),('wheel',current)]:
            assert len(r['samples'])==121
            c2[arm+'/'+r['mode']+'/'+r['shape']]=dict(**stats([t[-1] for t in r['samples'][21:]]),
                first_ms=r['samples'][0][-1]/1e6)
    assert len(c2)==26
    for name,row in c2.items():
        if name.startswith('projection/') or name.startswith('wheel/'):
            assert row['p50_ms']<1, (name,row)
    data=dict(d2=result,c2=c2)
    p=HERE/'matrices.json'
    if '--record' in __import__('sys').argv:
        p.write_text(json.dumps(data,indent=1)+'\n')
    assert load(p)==data
    print('D2 4 x 108 x 100, 4 x 900 pairs. Rust C2 14 x 100, wheel 2 x 6 x 100.')
if __name__=='__main__':main()
