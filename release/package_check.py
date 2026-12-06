"""Verify the 11 crates.io archives locally with the project's minimum Rust toolchain."""
import argparse
from graphlib import TopologicalSorter
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import subprocess
import tarfile
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
CARGO = ["cargo", "+1.90.0"]
PYTHON_MEMBER = "ontobase-python"


def checked(command, cwd, env, log):
    print("$", subprocess.list2cmdline(command), file=log, flush=True)
    result = subprocess.run(command, cwd=cwd, env=env, stdout=log, stderr=subprocess.STDOUT)
    print(f"exit={result.returncode}", file=log, flush=True)
    result.check_returncode()


def registry_packages(lock):
    return {(p["name"], p["version"]): p["checksum"] for p in lock["package"]
            if p.get("source", "").startswith("registry+")}


def file_hash(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read_archive(path, destination, license_text, version, first_party, locked):
    """Extract regular files inside one package root; inspect the bytes Cargo shipped."""
    prefix = path.name.removesuffix(".crate")
    names = set()
    with tarfile.open(path, mode="r:gz") as archive:
        for item in archive:
            parts = PurePosixPath(item.name).parts
            if (len(parts) < 2 or parts[0] != prefix or ".." in parts or "\\" in item.name
                    or ":" in item.name or not item.isfile() or item.name in names):
                raise ValueError(f"invalid archive member: {item.name!r}")
            names.add(item.name)
            dest = destination.joinpath(*parts)
            dest.parent.mkdir(parents=True, exist_ok=True)
            with archive.extractfile(item) as src, dest.open("xb") as output:
                shutil.copyfileobj(src, output)

    package = destination / prefix
    manifest = tomllib.loads((package / "Cargo.toml").read_text(encoding="utf-8"))
    info = manifest["package"]
    if f"{info['name']}-{info['version']}" != prefix or info["version"] != version:
        raise ValueError(f"package identity mismatch in {prefix}")
    if info["license"] != "Apache-2.0" or (package / "LICENSE").read_bytes() != license_text:
        raise ValueError(f"incorrect Apache license in {prefix}")
    for key in ("description", "repository", "keywords", "categories"):
        if not info.get(key):
            raise ValueError(f"missing {key} in {prefix}")
    if info["readme"] != "README.md" or not (package / info["readme"]).stat().st_size:
        raise ValueError(f"missing README in {prefix}")
    source = ROOT / "crates" / info["name"]
    for item in package.rglob("*"):
        if item.is_dir():
            continue
        relative = item.relative_to(package)
        if relative.as_posix() in {"Cargo.toml", "Cargo.lock", ".cargo_vcs_info.json"}:
            continue
        original = source / ("Cargo.toml" if relative.as_posix() == "Cargo.toml.orig" else relative)
        if not original.is_file() or file_hash(original) != file_hash(item):
            raise ValueError(f"archive member differs from checkout: {info['name']}/{relative}")
    archive_lock = tomllib.loads((package / "Cargo.lock").read_text(encoding="utf-8"))
    for key, digest in registry_packages(archive_lock).items():
        if key[0] not in first_party and locked.get(key) != digest:
            raise ValueError(f"archive registry input differs from the product lock: {key}")

    return {"name": info["name"], "file": path.name, "sha256": file_hash(path),
            "bytes": path.stat().st_size, "entries": len(names)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True, help="log and report directory")
    parser.add_argument("--target-dir", type=Path, help="reusable Cargo build cache")
    parser.add_argument("--allow-dirty", action="store_true", help="inspect a local review checkout")
    parser.add_argument("--offline", action="store_true", help="require cached crates and index")
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    target = args.target_dir or Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target/package-audit"))
    target = target.resolve()
    target.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, CARGO_TARGET_DIR=str(target), CARGO_TERM_COLOR="never")
    network = ["--offline"] if args.offline else []
    common = ["--locked", *network]
    options = [*common, *(["--allow-dirty"] if args.allow_dirty else [])]
    metadata = json.loads(subprocess.check_output(
        [*CARGO, "metadata", "--no-deps", "--format-version", "1", *common], cwd=ROOT, env=env))
    members = {m["name"]: m for m in metadata["packages"] if m["id"] in metadata["workspace_members"]}
    eligible = {n for n, m in members.items() if m["publish"] != []}
    if len(members) != 12 or eligible != members.keys() - {PYTHON_MEMBER} or len(eligible) != 11:
        raise ValueError("expected eleven publishable Rust crates and a publish=false Python binding")
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    dependencies = {n: sorted({d["name"] for d in members[n]["dependencies"] if d["name"] in eligible})
                    for n in sorted(eligible)}
    order = list(TopologicalSorter(dependencies).static_order())
    print("Package order:", ", ".join(order), flush=True)
    with (args.output / "file-lists.txt").open("w", encoding="utf-8") as log:
        for name in order:
            checked([*CARGO, "package", *options, "--list", "-p", name], ROOT, env, log)
    with (args.output / "archives.txt").open("w", encoding="utf-8") as log:
        checked([*CARGO, "package", *options, "--workspace", "--exclude", PYTHON_MEMBER],
                ROOT, env, log)

    original_lock = ROOT / "Cargo.lock"
    locked = registry_packages(tomllib.loads(original_lock.read_text(encoding="utf-8")))
    license_text = (ROOT / "LICENSE").read_bytes()
    records = []
    # Cargo has already verified each published manifest against its staged registry.
    # Additionally compile integration tests from the exact archived files in a
    # fresh workspace. Only the 11 first-party names resolve to the extracted paths.
    with tempfile.TemporaryDirectory(prefix="ontobase-crates-") as temp:
        directory = Path(temp)
        dirs = {}
        for name in order:
            dirname = f"{name}-{version}"
            dirs[name] = dirname
            path = target / "package" / (dirname + ".crate")
            records.append(read_archive(path, directory, license_text, version, eligible, locked))
        manifest = ['[workspace]', 'resolver = "3"', "members = " + json.dumps(list(dirs.values())),
                    "", "[patch.crates-io]"]
        manifest.extend(f'{name} = {{ path = "{dirname}" }}' for name, dirname in dirs.items())
        (directory / "Cargo.toml").write_text("\n".join(manifest) + "\n", encoding="utf-8")
        shutil.copyfile(original_lock, directory / "Cargo.lock")
        with (args.output / "unpacked-tests.txt").open("w", encoding="utf-8") as log:
            # Cargo drops optional Python-only dependencies from this audit workspace's lock.
            with subprocess.Popen([*CARGO, "metadata", "--format-version", "1", *network], cwd=directory,
                                  env=env, stdout=subprocess.PIPE, stderr=log) as proc:
                resolved = json.load(proc.stdout)
                if proc.wait():
                    raise RuntimeError("Cargo could not resolve the archived workspace")
            for package in resolved["packages"]:
                if package["name"] in eligible and Path(package["manifest_path"]).resolve().parent != directory / dirs[package["name"]]:
                    raise ValueError(f"expected extracted source for {package['name']}")
            local_lock = tomllib.loads((directory / "Cargo.lock").read_text(encoding="utf-8"))
            if any(locked.get(key) != digest for key, digest in registry_packages(local_lock).items()):
                raise ValueError("external input drift during archive test compilation")
            checked([*CARGO, "test", "--no-run", "--locked", *network, "--workspace", "--all-targets"],
                    directory, env, log)

    report = {"cargo": subprocess.check_output([*CARGO, "--version"], text=True).strip(),
              "python_publish": members[PYTHON_MEMBER]["publish"], "registry_packages": len(locked),
              "archives": records, "package_exit": 0, "unpacked_all_targets_exit": 0}
    (args.output / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"{len(records)} archives built, extracted and compiled with all targets. {PYTHON_MEMBER}: publish=false")


if __name__ == "__main__":
    main()
