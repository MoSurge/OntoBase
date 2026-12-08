"""Reconcile the release notices and Cargo.lock into a portable CycloneDX 1.5 inventory."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tomllib

from wheel_notices import ROOT, current_notice_dir


def digest(data):
    return hashlib.sha256(data).hexdigest()


def write(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=current_notice_dir())
    parser.add_argument("--reviewed-revision", required=True, help="Baseline for the dependency policy")
    args = parser.parse_args()
    meta = json.loads(subprocess.check_output(
        ["cargo", "+1.90.0", "metadata", "--all-features", "--locked", "--format-version", "1"], cwd=ROOT
    ))
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    registry = {(p["name"], p["version"]): p["checksum"] for p in lock["package"] if "checksum" in p}
    reviewed_lock = tomllib.loads(subprocess.check_output(
        ["git", "show", args.reviewed_revision + ":Cargo.lock"], cwd=ROOT
    ).decode("utf-8"))
    def external_sources(data):
        return {(p["name"], p["version"], p["source"], p.get("checksum"))
                for p in data["package"] if "source" in p}
    if external_sources(lock) != external_sources(reviewed_lock):
        raise ValueError("External package versions, origins or checksums differ from the reviewed lock")
    baseline = subprocess.check_output(["git", "show", args.reviewed_revision + ":deny.toml"], cwd=ROOT)
    if (ROOT / "deny.toml").read_bytes().replace(b"\r\n", b"\n") != baseline.replace(b"\r\n", b"\n"):
        raise ValueError("Dependency policy differs from the reviewed baseline")

    notices = (args.output / "THIRD-PARTY-NOTICES.txt").read_text(encoding="utf-8")
    index, *texts = notices.split("\n" + "=" * 72 + "\n")
    known = set()
    for entry in texts:
        fingerprint, body = entry.split("\n\n", 1)
        if digest(body.rstrip("\n").encode()) != fingerprint:
            raise ValueError("Bundled notice text digest mismatch")
        known.add(fingerprint)
    listed = {}
    for block in index.strip().split("\n\n"):
        header, *lines = block.strip().splitlines()
        if " | " not in header:
            continue
        identity, license_text = header.split(" | ", 1)
        name, version = identity.split()
        checksums = [line.split(": ", 1)[1] for line in lines if line.startswith("  Source archive SHA-256: ")]
        references = [line.rsplit(": ", 1)[1] for line in lines if re.search(r": [0-9a-f]{64}$", line)
                      and not line.startswith("  Source archive SHA-256: ")]
        if checksums != [registry[name, version]] or not references or not set(references) <= known:
            raise ValueError(f"Attribution or source checksum mismatch for {identity}")
        if (name, version) in listed:
            raise ValueError(f"Duplicate notice for {identity}")
        listed[name, version] = license_text
    if set(listed) != set(registry):
        raise ValueError("Notices and registry differ")

    components, ids = [], {}
    for pkg in sorted(meta["packages"], key=lambda p: (p["name"], p["version"])):
        name, version = pkg["name"], pkg["version"]
        identifier = f"pkg:cargo/{name}@{version}"
        ids[pkg["id"]] = identifier
        component = {"type": "library", "bom-ref": identifier, "name": name, "version": version,
                     "licenses": [{"expression": re.sub(r"\s*/\s*", " OR ", pkg["license"])}]}
        if pkg["source"]:
            if listed[name, version] != pkg["license"]:
                raise ValueError(f"Declared license mismatch for {identifier}")
            source = Path(pkg["manifest_path"]).parent
            archive = source.parents[2] / "cache" / source.parent.name / f"{name}-{version}.crate"
            with archive.open("rb") as stream:
                if hashlib.file_digest(stream, "sha256").hexdigest() != registry[name, version]:
                    raise ValueError(f"Cached source archive differs from Cargo.lock: {identifier}")
            component.update(purl=identifier, hashes=[{"alg": "SHA-256", "content": registry[name, version]}])
        components.append(component)
    deps = sorted(({"ref": ids[node["id"]], "dependsOn": sorted({ids[d["pkg"]] for d in node["deps"]})}
                   for node in meta["resolve"]["nodes"]), key=lambda d: d["ref"])
    if len(components) != len(registry) + len(meta["workspace_members"]):
        raise ValueError("Unaccounted package in resolution")
    write(args.output / "sbom.cdx.json", {"bomFormat": "CycloneDX", "specVersion": "1.5", "version": 1,
          "components": components, "dependencies": deps})
    write(args.output / "license-check.json", {
        "scope": "Full Cargo.lock including target alternatives, build and test dependencies",
        "registry_packages": len(registry), "workspace_packages": len(meta["workspace_members"]),
        "registry_archive_checksums_verified_against_lock": len(listed),
        "distinct_bundled_notice_texts_verified": len(known), "reviewed_policy": args.reviewed_revision,
        "policy_sha256_lf": digest(baseline.replace(b"\r\n", b"\n")),
        "file_sha256": {p: digest((args.output / p).read_bytes()) for p in
                        ["sbom.cdx.json", "THIRD-PARTY-NOTICES.txt", "RUST-STDLIB-NOTICES.html"]}})
    print(f"{len(registry)} registry packages, {len(meta['workspace_members'])} workspace members, {len(known)} notice texts")


if __name__ == "__main__":
    main()
