"""Windows/MSVC and Linux replay of the existing Release Q1 and Q5 tests."""
import os
import json
import pathlib
import subprocess
import sys
import argparse

HERE=pathlib.Path(__file__).resolve().parent
ROOT=HERE.parents[4]

def run(output):
    output.mkdir(parents=True,exist_ok=True)
    env=dict(os.environ,CARGO_TARGET_DIR=str(ROOT/'target/s16-build'),PYO3_NO_PYTHON='1')
    built=subprocess.check_output([
        'cargo','+1.90.0','test','--offline','--locked','--release','-p','ontobase-cli-sdk',
        '--test','rdf_differential','--test','rdf_noninterference','--no-run','--message-format=json'
    ],env=env,cwd=ROOT)
    expected={'rdf_differential','rdf_noninterference'}
    targets={p['target']['name']:p['executable'] for p in map(json.loads,built.splitlines())
             if p.get('executable') and p['target']['name'] in expected}
    if targets.keys()!=expected:
        raise RuntimeError(f"missing target {expected-targets.keys()}")
    for mode in ['cold','warm','evict','budget','concurrent','rotate']:
        for test,exe in sorted(targets.items()):
            f=output/f"{mode}-{pathlib.Path(exe).stem}.txt"
            result=subprocess.run([exe,'--nocapture','--test-threads=1'],cwd=ROOT,
                                  env=dict(env,ONTOBASE_S16_ROUND=mode),
                                  stdout=subprocess.PIPE,stderr=subprocess.STDOUT)
            f.write_bytes(result.stdout+f"\nexit={result.returncode}\n".encode())
            result.check_returncode()
            print(mode,test,'ok',flush=True)

if __name__=='__main__':
    p=argparse.ArgumentParser()
    p.add_argument('--output',type=pathlib.Path,default=ROOT/'target/s16-tmp/replay')
    run(p.parse_args().output)
