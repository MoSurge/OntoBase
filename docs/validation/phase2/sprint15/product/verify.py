"""Check the original candidate receipts and the later dependency patch separately."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tomllib

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[4]
RELEASE = ROOT / "release/v0.3"
SOURCE = "d2dd1a1b78e7f4c3e6aee876d8d70bf519b96309"
EVIDENCE = "9ebc5961dc5f4fac6ca44dcdcfcc649c61cc4bf8"
ANCHOR = "eca77b31858b80e72f190968f5de510be74b5d76"
MODEL = "6a1a2eb6d15622bf3c96857206351ba97e1af16c30d7a74ee38970e434e9407e"


def load(path):
    return json.loads(path.read_bytes())


def require(condition, subject):
    if not condition:
        raise ValueError(f"Invalid or incomplete evidence: {subject}")


def text(path):
    return path.read_text(encoding="utf-8")


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT)


def artifacts(directory):
    manifest = load(RELEASE / "manifest.json")
    require(manifest["engine_revision"] == SOURCE and manifest["version"] == "0.3.0"
            and manifest["status"] == "release-candidate", "candidate manifest")
    rows = manifest["artifacts"]
    require(len(rows) == 4 and {(r["kind"], r["platform"]) for r in rows} ==
            {(k, p) for k in ("cli", "wheel") for p in ("windows-x86_64", "linux-x86_64")}, "platforms")
    require(text(RELEASE / "SHA256SUMS").splitlines() ==
            [f"{r['sha256']}  {r['name']}" for r in rows], "checksum list")
    if directory is not None:
        for r in rows:
            path = directory / r["name"]
            require(path.stat().st_size == r["bytes"] and sha(path) == r["sha256"], path)
    return rows


def local_gates():
    paths = HERE / "gates"
    for name in ("fmt", "clippy", "deny", "msrv", "test"):
        log = text(paths / f"{name}.log")
        require(f"source={SOURCE}\n" in log and re.search(r"^exit=0 elapsed_seconds=", log, re.M), name)
    require("PYO3_NO_PYTHON=1 python_on_test_PATH=false" in text(paths / "test.log"), "no Python")
    freeze = load(paths / "trait-freeze.json")
    require(freeze["candidate"] == SOURCE and freeze["unchanged_original_methods"] == 122
            and freeze["unchanged_v02_methods"] == 110 and freeze["unchanged_builder_fields"] == 6
            and freeze["changed"] == [], "plugin freeze")
    audit = load(paths / "source-audit.json")
    require(audit["baseline"] == ANCHOR and not audit["production_violations"] and
            audit["added_tokens"]["production"] == {"unsafe": 0, "unwrap": 0, "expect": 0}, "source audit")
    licenses = json.loads(git("show", f"{EVIDENCE}:release/v0.3/license-check.json"))
    require(licenses["reviewed_policy"] == ANCHOR and licenses["registry_packages"] == 421
            and licenses["registry_archive_checksums_verified_against_lock"] == 421, "licenses")
    for name, digest in licenses["file_sha256"].items():
        require(hashlib.sha256(git("show", f"{EVIDENCE}:release/v0.3/{name}")).hexdigest() == digest, name)
    require(json.loads(git("show", EVIDENCE + ":release/v0.3/sbom.cdx.json"))["specVersion"] == "1.5", "CycloneDX")
    git("diff", "--exit-code", ANCHOR, SOURCE, "--", "deny.toml")


def security_patch():
    licenses = load(RELEASE / "license-check.json")
    revision = licenses["reviewed_policy"]
    require(re.fullmatch(r"[0-9a-f]{40}", revision), "security patch revision")
    workflow = text(ROOT / ".github/workflows/release.yml")
    require(re.findall(r"^\s*- run: python release/sbom\.py --reviewed-revision (\S+)", workflow, re.M)
            == [revision], "release workflow SBOM anchor")
    require(git("rev-parse", revision + "^@").decode().splitlines() == [EVIDENCE] and
            git("diff", "--name-only", EVIDENCE, revision).splitlines() == [b"Cargo.lock"], "lock-only commit")
    git("diff", "--exit-code", SOURCE, revision, "--", "crates", "Cargo.toml", "benches",
        "examples", "quickstart", "deny.toml")
    lock_bytes = git("show", revision + ":Cargo.lock")
    previous = tomllib.loads(git("show", EVIDENCE + ":Cargo.lock").decode())
    updated = tomllib.loads(lock_bytes.decode())
    old, = (p for p in previous["package"] if p["name"] == "serde_json")
    fixed, = (p for p in updated["package"] if p["name"] == "serde_json")
    require(old["version"] == "1.0.154" and fixed["version"] == "1.0.157"
            and old["checksum"] != fixed["checksum"], "serde_json security update")
    old.update(version=fixed["version"], checksum=fixed["checksum"])
    require(previous == updated, "unchanged remaining lock entries")

    policy = git("show", revision + ":deny.toml").replace(b"\r\n", b"\n")
    require(licenses["registry_packages"] == licenses["registry_archive_checksums_verified_against_lock"] == 421
            and licenses["policy_sha256_lf"] == hashlib.sha256(policy).hexdigest(), "patched lock archive and policy audit")
    require(set(licenses["file_sha256"]) == {"sbom.cdx.json", "THIRD-PARTY-NOTICES.txt", "RUST-STDLIB-NOTICES.html"},
            "patch license inventory")
    for name, digest in licenses["file_sha256"].items():
        require(sha(RELEASE / name) == digest, name)
    sbom = load(RELEASE / "sbom.cdx.json")
    registry = {(p["name"], p["version"]): [{"alg": "SHA-256", "content": p["checksum"]}]
                for p in updated["package"] if "checksum" in p}
    components = [c for c in sbom["components"] if "purl" in c]
    require(sbom["specVersion"] == "1.5" and len(components) == len(registry) == 421
            and {(c["name"], c["version"]): c["hashes"] for c in components} == registry, "patched CycloneDX")
    lock_digest = hashlib.sha256(lock_bytes.replace(b"\r\n", b"\n")).hexdigest()
    for gate in ("deny", "msrv", "test"):
        log = text(HERE / "security-patch" / f"{gate}.log")
        require(f"cargo_lock_sha256_lf={lock_digest}" in log.splitlines() and
                re.search(r"^exit=0(?:\s|$)", log, re.M), gate)
        if gate == "test":
            require("PYO3_NO_PYTHON=1 python_on_test_PATH=false" in log, "patched no-Python test")
    return {"advisories": ["RUSTSEC-2026-0649", "RUSTSEC-2026-0650"], "lock_revision": revision, "local_gates": 3,
            "archives_verified": len(registry)}


def platform(name, rows):
    base = HERE / name
    report = base / "platform"
    receipts = load(report / "manifest.json")
    selected = [r for r in rows if r["platform"] == f"{name}-x86_64"]
    hashes = {r["name"]: r["sha256"] for r in selected}
    require(receipts["engine_revision"] == SOURCE and receipts["artifacts"] == selected, report)
    for minor in range(11, 16):
        cell = text(report / f"cp3.{minor}.txt")
        require(cell.rstrip().endswith("cell_exit=0") and all(h in cell for h in hashes.values())
                and all(k in cell for k in ("typing_contract.py", "check_types.py", "w3c.py",
                                            "rdf_cancel_before_publish=0_commits")), f"{name} CPython 3.{minor}")
    seconds = []
    for n in (1, 2, 3):
        qs = load(report / f"quickstart-{n}.json")
        require(qs["status"] == "passed" and qs["assets"] == hashes and
                0 < qs["elapsed_seconds"] <= qs["limit_seconds"] == 300, f"{name} quickstart {n}")
        seconds.append(qs["elapsed_seconds"])
    for filename in ("twine.txt", "pypi-readme.txt", "examples.txt", "example-rdf-sparql.txt"):
        require(text(report / filename).rstrip().endswith("exit=0"), filename)
    require('"passed": 4' in text(report / "examples.txt") and
            "RDF lexical variants=2 formats=3" in text(report / "example-rdf-sparql.txt"), "five examples")
    if name == "linux":
        readelf = sorted(report.glob("readelf-*.txt"))
        require(len(readelf) >= 2 and text(report / "auditwheel.txt").rstrip().endswith("exit=0"), "ELF audit")
        for path in readelf:
            match = re.search(r"^maximum_required_glibc=(\d+)\.(\d+)$", text(path), re.M)
            require(match and tuple(map(int, match.groups())) <= (2, 28), path)
    package_dir = "package" if name == "windows" else "packages"
    packages = load(base / package_dir / "results.json")
    require(len({r["name"] for r in packages["archives"]}) == len(packages["archives"]) == 11
            and packages["python_publish"] == [] and packages["registry_packages"] == 421
            and packages["package_exit"] == packages["unpacked_all_targets_exit"] == 0, package_dir)
    upgrade = load(base / "upgrade/old-candidate.json")
    require(upgrade["exit_code"] == 0 and upgrade["old_candidate_differences"] == {"read": 0, "restored": 0}
            and set(hashes.values()) == {upgrade["candidate_cli_sha256"], upgrade["candidate_wheel_sha256"]}
            and all("U" + str(i) in upgrade for i in range(1, 7)), "U1-U6")
    for label in ("old-old", "old-candidate"):
        u7 = (HERE / "upgrade/windows/u7" / f"{label}.log" if name == "windows"
              else base / "upgrade" / f"u7-{label}.log")
        data = text(u7)
        require(f"revision={SOURCE}" in data and data.rstrip().endswith("exit_code=0")
                and "6 passed; 0 failed" in data and "15 passed; 0 failed; 2 ignored" in data, u7)
    return {"wheel_cells": 5, "archives": 11, "quickstart_seconds": seconds, "upgrade_groups": 7}


def benchmarks():
    base = HERE / "benchmarks"
    summary = load(base / "summary.json")
    require(summary["status"] == "passed" and summary["profile"] == "release" and summary["seed"] == 42
            and set(summary["suites"]) == {"reasoner", "ann", "qa", "recovery", "memory", "multimodal", "archive"}
            and load(base / "environment.json")["git_head_at_measurement"] == SOURCE, "release benchmarks")
    suites = summary["suites"]
    require(suites["reasoner"]["edits"] == 100_000 and suites["reasoner"]["differences"] == 0,
            "recursive updates")
    ann = suites["ann"]
    rates = {r["sigma"]: r for r in ann["rates"]}
    require((ann["rows"], ann["dim"], ann["queries"]) == (1_000_000, 1024, 16)
            and set(rates) == {"0.5%", "1.0%", "5.0%", "25.0%"}
            and all(r["recall@10"] >= 0.98 for r in rates.values())
            and all(rates[k]["scored"] < 0.15 * rates[k]["visible"] for k in ("5.0%", "25.0%")), "ANN")
    recovery = suites["recovery"]
    require(recovery["mvcc"]["mutations"] == 100_000 and recovery["mvcc"]["ghosts"] == 0
            and recovery["mvcc"]["mismatches"] == 0 and
            {(c["cut"], c["duplicate_effects"]) for c in recovery["crash_cuts"]} ==
            {("before", 0), ("after", 0)}, "recovery")
    require(suites["multimodal"]["exit_code"] == 0 and
            load(base / "multimodal/gates.json")["violations"] == [], "filtered multimodal queries")
    require(len(suites["memory"]) == 2 and all(r["exit_code"] == 0 for r in suites["memory"].values()), "memory")
    require(suites["archive"]["exit_code"] == 0 and all(suites["archive"]["bundle_cases"].get(k, 0) > 0
            for k in ("ontobase-storage-local", "ontobase-cli-sdk")), "bundle recovery")
    inputs = load(base / "multimodal/inputs-before.json")
    require(inputs and inputs == load(base / "multimodal/inputs-after.json")
            and {Path(k).parts[0] for k in inputs} == {"corpus", "real", "synthetic", "synthetic-ci"}
            and all(re.fullmatch("[0-9a-f]{64}", v["sha256"]) for v in inputs.values()),
            "frozen Sprint 10 inputs")
    tree = load(base / "frozen-tree-before.json")
    require(tree == load(base / "frozen-tree-after.json") and
            {k: v["sha256"] for k, v in tree.items() if v["type"] == "file"} ==
            {k: v["sha256"] for k, v in inputs.items()}, "full input directory")
    invalid = {}
    primary = {}
    for mode in ("raw", "chat-template"):
        dest = base / "qa" / mode
        audit = load(dest / "audit.json")
        rows = [json.loads(line) for line in text(dest / "cases.jsonl").splitlines()]
        require(audit["rows"] == len({(r["case"], r["method"]) for r in rows}) == len(rows) == 72
                and audit["exit_code"] == 0 and audit["model_sha256"] == MODEL
                and not any(audit["bait_hit_rows"].values()), mode)
        invalid[mode] = sum(not r["generation"]["valid_format"] for r in rows)
        require(invalid[mode] == audit["invalid_rows"], mode)
        for r in rows:
            key = (r["case"], r["method"])
            require(len(r["prompt"].encode()) == r["prompt_tokens"] <= r["prompt_limit"] <= 1152
                    and len(r["context"].encode()) == r["context_tokens"] <= r["context_limit"] <= 800
                    and 0 < r["generation"]["input_model_tokens"] <= r["prompt_limit"]
                    and 0 < r["generation"]["context_model_tokens"] <= r["context_limit"], key)
            if mode == "raw":
                primary[key] = r
            else:
                original = primary[key]
                require(r["raw_prompt_sha256"] == hashlib.sha256(original["prompt"].encode()).hexdigest()
                        and r["prompt"].count(original["prompt"]) == 1
                        and all(r[x] == original[x] for x in ("commit", "valid_at", "selected", "required",
                                                               "context", "question", "supported")), key)
    return {"suites": 7, "unchanged_vector_input_files": len(inputs),
            "answers_per_protocol": 72, "invalid_format": invalid}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", type=Path, help="Four original native artifacts built from " + SOURCE)
    args = parser.parse_args()
    local_gates()
    rows = artifacts(args.artifacts)
    report = {name: platform(name, rows) for name in ("windows", "linux")}
    print(json.dumps({"source": SOURCE, "gates": 5, "platforms": report, "benchmarks": benchmarks(),
                      "artifacts": rows, "security_patch": security_patch()}, indent=2))


if __name__ == "__main__":
    main()
