"""Run one named gate against the current local tree; keep raw output per attempt."""
import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
from datetime import datetime, timezone

ROOT = Path(__file__).resolve().parents[6]
SCRATCH = ROOT / "target/s14-product"
HERE = Path(__file__).resolve().parent
COMMANDS = {
    "fmt": ["cargo", "fmt", "--all", "--", "--check"],
    "clippy": ["cargo", "clippy", "--locked", "--workspace", "--all-targets", "--", "-D", "warnings"],
    "test-no-python": ["cargo", "test", "--locked", "--workspace"],
    "msrv": ["cargo", "+1.90.0", "build", "--locked", "--workspace"],
    "deny": ["cargo", "deny", "check", "--deny", "warnings"],
    "packages": [sys.executable,"release/package_check.py","--allow-dirty","--offline","--target-dir",str(SCRATCH/"build"),"--output",str(HERE/"windows-packages")],
}
def fingerprint():
    result = hashlib.sha256()
    files = subprocess.check_output(["git","ls-files","-co","--exclude-standard","-z","--","crates","Cargo.toml","Cargo.lock","deny.toml"], cwd=ROOT)
    for path in sorted(set(files.split(b"\x00"))-{b""}):
        file = ROOT / path.decode()
        if file.is_file():
            result.update(path+b"\x00"+hashlib.sha256(file.read_bytes()).digest())
    return result.hexdigest()
def main():
    cli=argparse.ArgumentParser(description=__doc__)
    cli.add_argument("gate",choices=COMMANDS)
    cli.add_argument("--attempt",default="final")
    args=cli.parse_args()
    if not args.attempt.replace("-","").isalnum():cli.error("invalid attempt")
    env=dict(os.environ,CARGO_TARGET_DIR=str(SCRATCH/("stable" if args.gate in ("test-no-python","clippy") else "build")),
             CARGO_INCREMENTAL="0",CARGO_PROFILE_TEST_DEBUG="0",CARGO_PROFILE_DEV_DEBUG="0",CARGO_BUILD_JOBS="6",CARGO_TERM_COLOR="never")
    if args.gate=="test-no-python":
        for k in ["PYTHONHOME","PYTHONPATH","VIRTUAL_ENV","PYO3_PYTHON"]:env.pop(k,None)
        names=["python.exe","python3.exe","py.exe"] if os.name=="nt" else ["python","python3"]
        env["PATH"]=os.pathsep.join(d for d in env["PATH"].split(os.pathsep) if d and not any(shutil.which(n,path=d) for n in names))
        assert all(not shutil.which(n,path=env["PATH"]) for n in names)
        env["PYO3_NO_PYTHON"]="1"
    cmd=COMMANDS[args.gate]
    out=HERE/f"{args.gate}-{args.attempt}.txt"
    start=time.monotonic()
    with out.open("w",encoding="utf-8",newline="\n") as log:
        log.write(f"utc={datetime.now(timezone.utc).isoformat()}\nsource_files_sha256={fingerprint()}\n")
        if args.gate=="test-no-python":log.write("PYO3_NO_PYTHON=1; python unavailable on subprocess PATH\n")
        log.write("$ "+subprocess.list2cmdline(cmd)+"\n");log.flush()
        with subprocess.Popen(cmd,cwd=ROOT,env=env,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,encoding="utf-8",errors="replace") as process:
            for line in process.stdout:
                log.write(line.replace(str(ROOT),"<repo>"))
                log.flush()
            rc=process.wait()
        log.write(f"exit={rc} elapsed_seconds={time.monotonic()-start:.3f}\n")
    print(out.name,rc,flush=True)
    sys.exit(rc)
if __name__=="__main__":main()
