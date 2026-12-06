"""Run the Q3/Q4 external consumer on the local checkout using the product dependency versions."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import time
import tomllib

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]


def main():
    probe = ROOT / "target/s14-product/query-consumer"
    (probe / "src").mkdir(parents=True, exist_ok=True)
    shutil.copyfile(HERE / "public-contract.rs", probe / "src/main.rs")
    shutil.copyfile(ROOT / "Cargo.lock", probe / "Cargo.lock")
    workspace = tomllib.loads((ROOT / "Cargo.lock").read_text("utf-8"))
    registry = {p["name"]: (p["version"], p.get("checksum")) for p in workspace["package"]
                if p["name"] in {"tempfile", "tokio", "serde_json", "blake3"}}
    manifest = ['[package]', 'name="s14-public-contract"', 'version="0.0.0"',
                'edition="2024"', 'publish=false', '[workspace]', 'resolver="3"', '[dependencies]']
    for name in ["ontobase-id", "ontobase-metamodel", "ontobase-cli-sdk", "ontobase-traits"]:
        manifest.append(f'{name}={{path={json.dumps((ROOT/"crates"/name).as_posix())}}}')
    for name, (version, _) in registry.items():
        manifest.append(f'{name}="={version}"')
    (probe / "Cargo.toml").write_text("\n".join(manifest) + "\n", encoding="utf-8")
    env = dict(os.environ, CARGO_TARGET_DIR=str(ROOT/"target/s14-product/build"),
               CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0", CARGO_TERM_COLOR="never")
    logs = []
    start = time.monotonic()
    for command in [["cargo","+1.90.0","metadata","--offline","--format-version","1"],
                    ["cargo","+1.90.0","run","--offline","--locked"]]:
        result = subprocess.run(command, cwd=probe, env=env, capture_output=True)
        logs.append("$ " + " ".join(command))
        if "metadata" in command and result.returncode == 0:
            locked={(p["name"], p["version"], p.get("checksum")) for p in workspace["package"]}
            candidate=tomllib.loads((probe / "Cargo.lock").read_text("utf-8"))
            shared={(p["name"], p["version"], p["checksum"]) for p in candidate["package"] if "checksum" in p}
            assert shared <= locked, sorted(shared - locked)
            logs.append(f"consumer registry packages matching product lock={len(shared)}")
        else:
            logs.append(result.stdout.decode("utf-8", errors="replace"))
        logs.append(result.stderr.decode("utf-8", errors="replace"))
        logs.append(f"exit={result.returncode}")
        if result.returncode:
            break
    logs.append(f"elapsed_seconds={time.monotonic()-start:.3f}")
    output="\n".join(logs).replace("\r\n","\n").replace(str(ROOT),"<checkout>")
    (HERE / "public-contract.log").write_text(output+"\n",encoding="utf-8",newline="\n")
    print(output)
    raise SystemExit(result.returncode)


if __name__ == "__main__":
    main()
