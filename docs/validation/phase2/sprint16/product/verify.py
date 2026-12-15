"""Read-only Sprint 16 receipt verifier. Requires Python 3.11+ with assertions enabled."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import tarfile
import tomllib
import subprocess
import sys
sys.dont_write_bytecode=True
from audit import scan, dco, git, HERE, ROOT

def sha(path):
    raw=path.read_bytes()
    if path.is_relative_to(HERE) and path.suffix!='.gz':
        raw=raw.replace(b'\r\n',b'\n')
    return hashlib.sha256(raw).hexdigest()

def data(rel):
    return json.loads((HERE/rel).read_bytes())

def run(script,*args):
    subprocess.run([sys.executable,'-B',str(HERE/script),*args],cwd=ROOT,check=True)

def rounds():
    checks={}
    for mode in ('cold','warm','budget','evict','concurrent','rotate'):
        def log(group):
            f,=HERE.glob(mode+'-rdf_'+group+'-*.txt')
            t=f.read_text(encoding='utf-8')
            assert '0 failed' in t and t.strip().endswith('exit=0')
            return t
        q1=log('differential')
        q5=log('noninterference')
        for view in ('AuthorizedDomain','Global'):
            assert q1.count(f'Q1 view={view} checked=1536 mismatch=0')==1
        assert q5.count('Q5 pairs=288 diff=0 hidden_flood=2049 request_candidate_limit=2048')==1
        assert 'hidden_blank_privileged=1' in q5 and 'cache_epoch_rotation_and_short_deadline ... ok' in q5
        assert 'history_first_fill=1 real_hit=1 new_generation_fill=1 expired_denied=1 surviving_epoch_fill=1' in q5
        assert 'overlay_removed=1 proposed_removed=1 retained=2/2 valid_end_excluded=true persisted_epoch_unchanged=true' in q5
        checks[mode]=dict(Q1=3072,Q5=288,differences=0)
    return checks

def chain():
    s=data('chain/results.json')
    assert s['cases_sha256']==sha(HERE/'chain/cases.json.gz')
    assert not s['failures'],s['failures']
    pooled=data('chain/pooled.json')
    assert pooled['same_non_timing_fields']==10080
    for candidate in pooled['runs'].values():
        assert set(candidate)=={'256','512','1024'}
        for row in candidate.values():
            assert row['both_cached']['n']==716 and row['both_cached']['p50_ms']<10
    out={}
    for panel in ('frozen','blind'):
        for kind in ('guided','default'):
            name=panel+'-stable-'+kind
            row=s['runs'][name]
            assert set(row)=={'256','512','1024'}
            assert row['512']['both_cached']['p50_ms']<10
            for b,r in row.items():
                assert r['n']==240 and r['s3_n']==60 and r['s3_expired']==r['leak']==0
                assert r['control']==[40,40]
                if kind=='guided':
                    assert r['complete80']>=60
                    assert all(r['hop'][str(k)]['packed']>=n for k,n in [(2,29),(3,20),(4,10)])
                elif panel=='frozen':
                    assert r['complete80']==30
                assert r['complete80']==s['runs'][panel+'-none-'+kind][b]['complete80']
            out[name]=dict(complete=[row[b]['complete80'] for b in ('256','512','1024')],
                           warm512=row['512']['both_cached'])
    return out

def gates():
    tests={}
    for tag in ('fmt','clippy','deny','msrv','test'):
        txt=(HERE/(tag+'.txt')).read_text(encoding='utf-8')
        assert txt.rstrip().endswith('exit=0'),tag
        if tag=='deny':assert 'advisories ok, bans ok, licenses ok, sources ok' in txt
        if tag=='test':
            assert 'history_first_fill' in txt or 'retired_manifest_and_changed_incarnation_never_hit_the_warm_slot ... ok' in txt
            assert 'python_on_test_PATH=false' in txt and 'FAILED' not in txt
            tests={k:sum(map(int,re.findall(r'(\d+) '+k,txt))) for k in ('passed','failed','ignored')}
            assert tests==dict(passed=374,failed=0,ignored=18)
            for key in ['unsupported_features_report_original_utf8_columns_and_spans',
                        'four_entries_lru_per_partition','cancellation_overquota_and_active_pins_do_not_lend_bytes',
                        'scope_collision_hidden_epoch_branch_and_policy_isolation']:
                assert key+' ... ok' in txt
    return tests

def archives(folder, record, source):
    """Hash the generated tarballs directly. Only the summary is needed for later checks."""
    items=[]
    for archive in data('packages/results.json')['archives']:
        file=folder/archive['file']
        assert file.name==archive['name']+'-0.4.0.crate'
        assert sha(file)==archive['sha256'] and file.stat().st_size==archive['bytes']
        with tarfile.open(file,'r:gz') as t:
            g=json.load(t.extractfile(file.stem+'/.cargo_vcs_info.json'))
            assert g['git']['sha1']==source and not g['git'].get('dirty')
            assert g['path_in_vcs']=='crates/'+archive['name']
            assert t.extractfile(file.stem+'/LICENSE').read()==(ROOT/'LICENSE').read_bytes()
        items.append(dict(archive,git=g))
    assert len(items)==11
    if record:
        (HERE/'packages/source.json').write_text(json.dumps(items,indent=2)+'\n',encoding='utf-8')
    assert data('packages/source.json')==items

def package():
    p=data('packages/results.json')
    assert p['registry_packages']==421 and p['python_publish']==[]
    assert p['package_exit']==p['unpacked_all_targets_exit']==0 and len(p['archives'])==11
    sources=data('packages/source.json')
    assert len(sources)==11
    for stored,archive in zip(sources,p['archives'],strict=True):
        assert stored['git']['git']=={'sha1':data('audit.json')['source']}
        assert dict(stored,git=None)==dict(archive,git=None)
    assert len({r['name'] for r in p['archives']})==11
    assert all('0.4.0' in str(row) for row in p['archives'])
    windows=HERE/'windows-checks/v04'
    run('windows-checks/verify.py',windows)
    w=data(windows/'checks.json')
    assert w['version']=='0.4.0' and w['profile']=='release'
    for log in ('cli-build.txt','wheel-build.txt','package.txt'):
        assert (HERE/log).read_text(encoding='utf-8').rstrip().endswith('exit=0'),log
    assert data('upgrade/consumer.json')['revision']==data('audit.json')['source']
    compare=data('upgrade/old-candidate.json')
    assert compare['old_candidate_differences']=={'read':0,'restored':0}
    assert compare['compared_observables']=={'read':16,'restored':14}
    assert compare['release_artifacts']==4 and compare['old_database_files']>0
    assert compare['remote_source_git']=='74bec2106c424a88a1480461eda89e91329d3431'
    for kind,name in [('cli','ontobase.exe'),('wheel','ontobase-0.4.0-cp310-abi3-win_amd64.whl')]:
        assert w['artifacts'][name]['sha256']==compare['candidate_'+kind+'_sha256']
    assert data('c2/wheel.json')['version']=='0.4.0'
    folder=ROOT/'release/v0.4'
    sbom=data(folder/'sbom.cdx.json')
    rec=data(folder/'license-check.json')
    assert sbom['specVersion']=='1.5' and sbom['bomFormat']=='CycloneDX' and len(sbom['components'])==433
    reviewed='8289dfee070ba692111926e8c0a800c5bd8657b6'
    assert rec['reviewed_policy']==reviewed
    assert rec['policy_sha256_lf']==hashlib.sha256((ROOT/'deny.toml').read_bytes().replace(b'\r\n',b'\n')).hexdigest()
    deps={(r['name'],r['version']):r['checksum'] for r in tomllib.loads((ROOT/'Cargo.lock').read_text())['package'] if 'source' in r}
    assert deps=={(r['name'],r['version']):r['hashes'][0]['content'] for r in sbom['components'] if 'hashes' in r}
    assert rec['registry_packages']==rec['registry_archive_checksums_verified_against_lock']==421
    for f,h in rec['file_sha256'].items():
        assert sha(folder/f)==h,f
    return dict(archives=11,python_publish=False,windows_interpreters=5,artifacts=w['artifacts'],sbom=433)

def main():
    if not __debug__:raise SystemExit('Enable assertions')
    ap=argparse.ArgumentParser()
    ap.add_argument('--archives',type=Path,help='optional live .crate directory')
    ap.add_argument('--record',action='store_true',help='update the evidence receipt')
    ap.add_argument('--replay-chain',action='store_true',help='requires the frozen local stage 2 dataset and tokenizer')
    opts=ap.parse_args()
    a=data('audit.json')
    assert a==scan(a['source']) and a['version']=='0.4.0'
    assert not git('diff',a['source'],'HEAD','--','crates','Cargo.toml','Cargo.lock','release','deny.toml','quickstart')
    commits=dco('HEAD')
    frozen=data('freeze.json')
    assert frozen['candidate']==a['source'] and frozen['registry']==421
    assert frozen['methods']=={'ADR-023':122,'v0.2':110,'v0.3.1':126}
    assert (frozen['frozen']['trait'],frozen['frozen']['enum'],frozen['frozen']['struct'],frozen['builder_fields'])==(10,29,104,6)
    assert not frozen['changed'] and not frozen['deny_diff']
    assets=data('assets-after.json')
    assert assets==data('assets-before.json')==data('../preflight/assets.json') and len(assets['trees'])==9
    assert assets['sprint10']=='03f2e95f3a38666b016fdaf816bdbf5e4fe084b17dfac9575e3f66f303211485'
    for args in [('ann/verify.py',),('lake/bench.py','--verify'),('upgrade/run.py','verify'),('matrix.py',)]:
        run(*args)
    retrieval=(HERE/'chain/query-tests.log').read_text(encoding='utf-8')
    assert '9 passed; 0 failed' in retrieval and retrieval.rstrip().endswith('exit=0')
    run('chain/pooled.py','verify')
    if opts.replay_chain:run('chain/score.py')
    if opts.archives:archives(opts.archives,opts.record,a['source'])
    result=dict(source=a['source'],version=a['version'],registry=421,protected_trees=9,
                workspace=gates(),rounds=rounds(),retrieval=chain(),package=package())
    result['sha256']={p.relative_to(HERE).as_posix():sha(p) for p in sorted(HERE.rglob('*'))
        if p.is_file() and p.name not in ('receipt.json','README.md') and '__pycache__' not in p.parts}
    if opts.record:
        (HERE/'receipt.json').write_text(json.dumps(result,indent=2,sort_keys=True)+'\n',encoding='utf-8')
    assert data('receipt.json')==result
    print('PASS',result['source'],'signed commits',len(commits),'files',len(result['sha256']))
if __name__=='__main__':main()
