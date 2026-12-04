"""Resolve the proposed Sprint 11 Cargo edges in a disposable copy of the pinned sources."""

import argparse
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tomllib
import zipfile


ROOT = Path(__file__).resolve().parents[5]
BASE = "20880e5d4589a85be108213626be6e381d913d6d"
MEMORY = "ontobase-memory"
RUNTIME = "ontobase-runtime"


def output(*cmd, cwd):
    return subprocess.check_output(cmd, cwd=cwd)


def digest(path):
    return hashlib.sha256(path.read_bytes().replace(b"\r\n", b"\n")).hexdigest()


def locked(work):
    packages = tomllib.loads((work / "Cargo.lock").read_text(encoding="utf-8"))["package"]
    return {(p["name"], p["version"], p.get("source")): p for p in packages}


def metadata(work, host, *, lock):
    cmd = ["cargo", "+1.90.0", "metadata", "--format-version", "1", "--offline",
           "--filter-platform", host]
    if lock:
        cmd.append("--locked")
    return json.loads(output(*cmd, cwd=work))


def graphs(meta):
    packages = {p["id"]: p for p in meta["packages"]}
    features = {}
    local = {}
    for node in meta["resolve"]["nodes"]:
        pkg = packages[node["id"]]
        if pkg["source"]:
            features[node["id"]] = sorted(node["features"])
        else:
            local[pkg["name"]] = sorted(
                packages[dep["pkg"]]["name"] for dep in node["deps"]
                if not packages[dep["pkg"]]["source"]
                and any(kind["kind"] != "dev" for kind in dep["dep_kinds"])
            )
    return features, local


def create(work, base):
    work.mkdir(parents=True, exist_ok=False)
    # Read only files from the named Git tree. The destination is a new directory.
    archive = output("git", "archive", "--format=zip", base, "Cargo.toml",
                     "Cargo.lock", "deny.toml", "crates", cwd=ROOT)
    with zipfile.ZipFile(io.BytesIO(archive)) as snapshot:
        snapshot.extractall(work)


def add_edges(work):
    root = work / "Cargo.toml"
    text = root.read_text(encoding="utf-8")
    assert text.count("members = [\n") == 1
    root.write_text(text.replace("members = [\n", 'members = [\n    "crates/ontobase-memory",\n'),
                    encoding="utf-8")
    runtime = work / "crates" / RUNTIME / "Cargo.toml"
    text = runtime.read_text(encoding="utf-8")
    assert text.count("\n[dependencies]\n") == 1
    runtime.write_text(text.replace("\n[dependencies]\n", '\n[dependencies]\n'
                                     'ontobase-memory = { version = "0.1.0", path = "../ontobase-memory" }\n'),
                       encoding="utf-8")
    package = work / "crates" / MEMORY
    (package / "src").mkdir(parents=True)
    (package / "Cargo.toml").write_text(
        '[package]\nname = "ontobase-memory"\nversion.workspace = true\n'
        'edition.workspace = true\nrust-version.workspace = true\nlicense.workspace = true\n'
        '\n[dependencies]\nontobase-id.workspace = true\nontobase-traits.workspace = true\n',
        encoding="utf-8")
    (package / "src/lib.rs").write_text("#![forbid(unsafe_code)]\n", encoding="utf-8")


def verify(work, base):
    rustc = output("rustc", "+1.90.0", "-vV", cwd=work).decode()
    host = next(line.removeprefix("host: ") for line in rustc.splitlines() if line.startswith("host: "))
    hashes = {"base_lock": digest(work / "Cargo.lock"), "deny_config": digest(work / "deny.toml")}
    before = locked(work)
    features, old_edges = graphs(metadata(work, host, lock=True))
    add_edges(work)
    meta = metadata(work, host, lock=False)
    after = locked(work)
    key = (MEMORY, "0.1.0", None)
    runtime = (RUNTIME, "0.1.0", None)
    assert after.keys() - before.keys() == {key} and not before.keys() - after.keys()
    assert [k for k in before if after[k] != before[k]] == [runtime]
    assert after[runtime] == dict(before[runtime],
                                  dependencies=sorted([*before[runtime]["dependencies"], MEMORY]))
    new_features, new_edges = graphs(meta)
    assert features == new_features
    assert new_edges == {**old_edges, MEMORY: ["ontobase-id", "ontobase-traits"],
                         RUNTIME: sorted([*old_edges[RUNTIME], MEMORY])}
    package = next(p for p in meta["packages"] if p["name"] == MEMORY)
    assert (package["license"], package["rust_version"], package["edition"]) == ("Apache-2.0", "1.90", "2024")
    assert hashes["deny_config"] == digest(work / "deny.toml")
    hashes["probe_lock"] = digest(work / "Cargo.lock")
    return {"base_commit": base, "host": host, "sha256_lf": hashes,
            "registry_packages_locked_before_and_after": sum(k[2] is not None for k in before),
            "host_metadata_registry_nodes_with_identical_features": len(features),
            "workspace_members_before": len(old_edges), "workspace_members_with_probe": len(new_edges),
            "lock_added": [MEMORY], "lock_changed": [RUNTIME], "lock_removed": [],
            "added_registry_packages": 0, "new_deny_exceptions": 0,
            "normal_and_build_local_edges": new_edges}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="new directory outside the tracked source tree")
    parser.add_argument("--base", default=BASE, help="commit with the approved Sprint 10 sources")
    args = parser.parse_args()
    base = output("git", "rev-parse", "--verify", f"{args.base}^{{commit}}", cwd=ROOT).decode().strip()
    create(args.directory, base)
    print(json.dumps(verify(args.directory.resolve(), base), indent=2))
