"""Rebuild the archived single-process 8,192d kernel comparison (Rust 1.90)."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


HERE = Path(__file__).resolve().parent


def main():
    freeze = json.loads((HERE / "freeze.json").read_text(encoding="utf-8"))
    with tempfile.TemporaryDirectory(prefix="ontobase-nibble-") as tmp:
        work = Path(tmp)
        shutil.copyfile(HERE / "probe.rs", work / "probe.rs")
        for label in ("legacy", "new"):
            src = work / label
            src.mkdir()
            for name in ("quant.rs", "kernels.rs"):
                path = f"crates/ontobase-segment/src/vector/{name}"
                obj = (f"{freeze['base_git_commit']}:{path}" if label == "legacy"
                       else freeze["source_git_blobs"][path])
                (src / name).write_bytes(subprocess.check_output(
                    ["git", "cat-file", "blob", obj], cwd=HERE))
            binary = f"probe_{label}"
            cmd = ["rustc", "+1.90.0", "--edition=2024", "-C", "opt-level=3",
                   "-C", "codegen-units=1", "-A", "dead_code", "--emit=link,asm",
                   "--crate-name", binary, "probe.rs"]
            if label == "new":
                cmd.extend(["--cfg", "candidate"])
            subprocess.run(cmd, check=True, cwd=work)
            asm = (work / f"{binary}.s").read_text(encoding="utf-8").lower()
            counts = {op: len(re.findall(rf"^\s*{op}\s", asm, re.MULTILINE))
                      for op in ("vpgatherdd", "vpshufb")}
            print(f"{label} assembly sites: {counts}", flush=True)
            exe = work / (binary + (".exe" if os.name == "nt" else ""))
            subprocess.run([exe], check=True, cwd=work)


if __name__ == "__main__":
    main()
