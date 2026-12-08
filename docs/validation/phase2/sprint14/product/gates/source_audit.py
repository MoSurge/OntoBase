"""Audit authored Rust tokens in the actual library, binary and build-script module trees."""
import argparse
from collections import Counter
import difflib
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]
BASE = "8dc0cbf567568b59427e2073b794df9aa98e91a2"
KINDS = ("unsafe", "unwrap", "expect")


def command(args, **kwargs):
    return subprocess.check_output(args, encoding="utf-8", **kwargs)


def inspect(checkout, auditor, temp):
    meta = json.loads(command(["cargo", "+1.90.0", "metadata", "--no-deps", "--offline",
                               "--locked", "--format-version", "1"], cwd=checkout))
    roots = set()
    for package in meta["packages"]:
        for t in package["targets"]:
            if {"lib", "cdylib", "rlib", "bin", "proc-macro", "custom-build"} & set(t["kind"]):
                roots.add(Path(t["src_path"]).relative_to(checkout).as_posix())
    paths = sorted(p.relative_to(checkout).as_posix() for p in (checkout / "crates").rglob("*.rs"))
    roots_list, all_list = temp / "roots.txt", temp / "sources.txt"
    roots_list.write_text("\n".join(sorted(roots)), encoding="utf-8")
    all_list.write_text("\n".join(paths), encoding="utf-8")
    sites = Counter()
    classes = Counter()
    for line in command([str(auditor), str(checkout), str(roots_list), str(all_list)]).splitlines():
        cols = line.split("\t")
        if cols[0] == "FILE":
            classes[cols[2]] += 1
        else:
            path, number, _, kind, where = cols
            sites[(path.replace("\\", "/"), int(number), kind, where)] += 1
    return {"roots": sorted(roots), "classes": classes, "sites": sites}


def fingerprint(root):
    h = hashlib.sha256()
    for f in sorted((root / "crates").rglob("*.rs")):
        h.update(f.relative_to(root).as_posix().encode() + b"\0")
        h.update(hashlib.sha256(f.read_bytes().replace(b"\r\n", b"\n")).digest())
    return h.hexdigest()


def totals(sites):
    sums = Counter()
    for (_, _, kind, where), count in sites.items():
        sums[(kind, where)] += count
    return {where: {k: sums[(k, where)] for k in KINDS} for where in ("production", "test")}


def added(old_sites, new_sites, base):
    delta = Counter()
    line_maps = {}
    for (path, line, kind, where), n in sorted(new_sites.items()):
        if path not in line_maps:
            old = base / path
            map_ = {}
            if old.is_file():
                a = old.read_text(encoding="utf-8").splitlines()
                b = (ROOT/path).read_text(encoding="utf-8").splitlines()
                for i, j, count in difflib.SequenceMatcher(None, a, b, autojunk=False).get_matching_blocks():
                    map_.update((j+k+1, i+k+1) for k in range(count))
            line_maps[path] = map_
        m = old_sites[(path, line_maps[path].get(line), kind, where)]
        if n > m:
            delta[(path, line, kind, where)] = n-m
    return delta


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", default=BASE)
    parser.add_argument("--output", type=Path, default=HERE/"source-audit.json")
    parser.add_argument("--target-dir", type=Path, default=ROOT/"target/s14-product/audit")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        temp = Path(tmp).resolve()
        base = temp / "baseline"
        base.mkdir()
        with tempfile.TemporaryFile() as tar:
            subprocess.run(["git", "archive", args.baseline, "crates", "Cargo.toml", "Cargo.lock",
                            "README.md", "LICENSE"], cwd=ROOT, stdout=tar, check=True)
            tar.seek(0)
            with tarfile.open(fileobj=tar) as archive:
                archive.extractall(base, filter="data")
        audit = temp/"audit"
        (audit/"src").mkdir(parents=True)
        (audit/"Cargo.toml").write_text("""[package]
name = "source-audit"
version = "0.0.0"
edition = "2024"
publish = false
[workspace]
[dependencies]
proc-macro2 = {version="=1.0.107",features=["span-locations"]}
quote = "=1.0.47"
unicode-ident = "=1.0.27"
syn = {version="=2.0.119",features=["full","visit"]}
""", encoding="utf-8")
        shutil.copyfile(HERE/"source-audit.rs", audit/"src/main.rs")
        target = args.target_dir.resolve()
        env = dict(os.environ, CARGO_TARGET_DIR=str(target))
        command(["cargo", "+1.90.0", "build", "--offline", "--quiet"], cwd=audit, env=env)
        auditor = target/"debug"/("source-audit.exe" if os.name=="nt" else "source-audit")
        before, after = inspect(base, auditor, temp), inspect(ROOT, auditor, temp)
        delta = added(before["sites"], after["sites"], base)
        violations = [{"path": p, "line": n, "token": k, "count": count}
                      for (p,n,k,w),count in sorted(delta.items()) if w == "production"]
        result = {"baseline": args.baseline, "candidate_rust_sources_sha256_lf": fingerprint(ROOT),
                  "toolchain": command(["rustc", "+1.90.0", "--version"]).strip(),
                  "coverage": "all authored Rust in crates; token stream scans include macro inputs; test-only AST items, test-only modules and integration targets reported separately",
                  "baseline_source_files": before["classes"], "candidate_source_files": after["classes"],
                  "production_targets": after["roots"],
                  "baseline_tokens": totals(before["sites"]), "candidate_tokens": totals(after["sites"]),
                  "exit_code": int(bool(violations)),
                  "added_tokens": totals(delta), "production_violations": violations,
                  "baseline_expect_files": sorted({p for (p,_,k,w) in before["sites"]
                                                   if k=="expect" and w=="production"}),
                  "baseline_unsafe_files": sorted({p for (p,_,k,w) in before["sites"]
                                                   if k=="unsafe" and w=="production"})}
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(result, indent=2)+"\n", encoding="utf-8", newline="\n")
        print("added production", result["added_tokens"]["production"])
        print("added tests", result["added_tokens"]["test"])
        return int(bool(violations))


if __name__ == "__main__":
    raise SystemExit(main())
