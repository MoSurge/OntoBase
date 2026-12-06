"""Run all four offline demos against an installed wheel and selected executables."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import time
from importlib import metadata

HERE = Path(__file__).resolve().parent


def binary(path):
    name = shutil.which(str(path))
    if not name:
        raise argparse.ArgumentTypeError(f"executable unavailable: {path}")
    return str(Path(name).resolve())


def digest(name):
    with open(name,"rb") as src:
        return hashlib.file_digest(src,"sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--offline",action="store_true",required=True)
    parser.add_argument("--cli",type=binary,default="ontobase")
    parser.add_argument("--host",type=binary,default="review_host")
    parser.add_argument("--output",type=Path,help="optional JSON result path")
    options = parser.parse_args()
    import ontobase._native as native
    result = {"mode":"offline","python":sys.version.split()[0],"wheel_version":metadata.version("ontobase"),
              "cli_version":subprocess.check_output([options.cli,"--version"],text=True).strip(),
              "native_extension_sha256":digest(native.__file__),"cli_sha256":digest(options.cli),
              "host_sha256":digest(options.host),"examples":{}}
    if result["cli_version"].split()[-1] != result["wheel_version"]:
        raise RuntimeError("CLI/wheel version mismatch")
    for name, args in [("mcp-client-configs",["--cli",options.cli]),
                       ("constrained-extraction-agent",["--host",options.host]),
                       ("bitemporal-memory-telemetry",[]),("agent-loop-adapter",[])]:
        before = time.monotonic()
        proc = subprocess.run([sys.executable,str(HERE/name/"run.py"),"--offline",*args],
                              stdout=subprocess.PIPE, text=True,encoding="utf-8",timeout=180)
        row = {"exit":proc.returncode,"seconds":round(time.monotonic()-before,3)}
        if proc.returncode == 0:
            row["assertions"] = json.loads(proc.stdout)
        result["examples"][name] = row
        print(f"{name}: exit={proc.returncode}",file=sys.stderr)
    result["passed"] = sum(v["exit"] == 0 for v in result["examples"].values())
    report = json.dumps(result,indent=2,ensure_ascii=False)+"\n"
    print(report,end="")
    if options.output:
        options.output.parent.mkdir(parents=True,exist_ok=True)
        options.output.write_text(report,encoding="utf-8")
    return int(result["passed"] != 4)


if __name__ == "__main__":
    raise SystemExit(main())
