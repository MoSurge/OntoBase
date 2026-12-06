"""Rebuild the public API inventory from three immutable git trees using Rust 1.90 and syn."""
from collections import Counter
import argparse
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]
REVISIONS = {
    "v0.1": "f0d138756de3d771a4cf3daa554029bed24721b8",
    "v0.2": "74bec2106c424a88a1480461eda89e91329d3431",
    "candidate": "eca77b31858b80e72f190968f5de510be74b5d76",
}
SRC = "crates/ontobase-traits/src/"
BUILDER = "crates/ontobase-runtime/src/lib.rs"
PLUGINS = {"StorageBackend", "CatalogControlPlane", "ActionRuntime", "ReasoningScheduler",
           "SecurityEvaluator", "FederationProvider"}
CLOSED = {
    "ChangeKind", "FactKind", "TrustTier", "ScoreOrder", "Evidence", "ProbabilityScope",
}
LEGACY = {"FieldFormat", "FieldValue", "VectorMetric"}
OPTIONS = {"WriteOptions", "CompactionOptions", "ReasoningBudget", "SandboxRequest",
           "ExplainOptions", "BundleLimits", "WarmupHint", "L1Query"}
SPECIAL = {
    "CatalogControlPlane.warmup": "hint only; no effect",
    "CatalogControlPlane.read_ontology": "absent model on a legacy TBox-only epoch",
    "QueryEntailment.catalog_program": "no catalog-completeness claim",
    "ReasoningScheduler.what_if_with_texts": "reject nonempty text map; otherwise delegate, mark ExternalUntrusted",
    "StorageBackend.memory_descriptors": "aligned None entries for legacy stores without memory roots",
    "StorageBackend.extraction_supports": "aligned empty lists for legacy stores without extraction roots",
    "StorageBackend.extraction_sources": "project source IDs from the same support read; propagate errors",
    "StorageBackend.apply_multimodal_v2": "checked V2 to legacy conversion before calling legacy writer",
    "StorageBackend.apply_multimodal": "delegate empty media only; otherwise Unsupported",
    "StorageBackend.media_delta_v2": "lossless legacy overlay conversion on success; propagate errors",
    "StorageBackend.node_liveness": "use L0 nodes; empty overlay only for the named unsupported legacy overlay",
    "StorageBackend.intern_texts": "ordered per-item writes; successful prefix can persist on later error",
    "SecurityEvaluator.memory_access_domain": "no domain; access heat disabled",
    "SecurityEvaluator.disclose_lake_core_schema": "deny disclosure",
    "SecurityEvaluator.evaluate_action_escalation": "enforce the mandatory risk/taint floor",
    "ActionRuntime.request_approval": "check control then ApprovalRequired; no guest or durable ticket guarantee",
}


def output(args, cwd, **kwargs):
    return subprocess.check_output(args, cwd=cwd, **kwargs)


def trees(pack, tool):
    result = {}
    for label, rev in REVISIONS.items():
        root = pack / label
        root.mkdir()
        raw = output(["git", "archive", rev, SRC, BUILDER], ROOT)
        with tarfile.open(fileobj=io.BytesIO(raw)) as files:
            files.extractall(root, filter="data")
        paths = [p.relative_to(root).as_posix() for p in sorted((root / SRC).rglob("*.rs"))]
        paths.append(BUILDER)
        raw = output([tool, *paths], root, encoding="utf-8")
        result[label] = [json.loads(line) for line in raw.splitlines()]
    return result


def exported_name(row):
    if row["file"] == BUILDER:
        return "runtime::" + row["name"]
    if "/media/media_v2.rs" in row["file"]:
        return "media_v2::" + row["name"]
    return row["name"]


def main_items(rows):
    return {exported_name(row): row for row in rows
            if row["kind"] in {"trait", "enum", "struct", "fn", "const", "type", "mod"}
            and (row["file"] != BUILDER or row["name"] == "OntoBaseBuilder")}


def classify(name, row):
    kind, info = row["kind"], row["details"]
    if kind == "trait":
        return "injected plugin" if name in PLUGINS else "session / reader contract"
    if kind == "enum":
        if "# [non_exhaustive]" in info["attrs"]:
            return "open enum; wildcard required"
        if name in CLOSED:
            return "closed semantic domain"
        return "legacy enum; V2 extension" if name in LEGACY else "exhaustive public enum; separate successor"
    if kind == "struct":
        if "# [non_exhaustive]" in info["attrs"]:
            return "non-exhaustive record"
        if not all(f["public"] for f in info["fields"]):
            return "opaque / partly opaque record"
        if name in OPTIONS:
            return "literal configuration; separate successor"
        if name == "runtime::OntoBaseBuilder":
            return "six required named plugin fields"
        return "literal record; frozen shape"
    return "preserve published name, type and meaning"


def default(method, key):
    body = method["body"]
    if body is None:
        return "required", ""
    compact = re.sub(r"\s+", "", body)
    operation = re.search(r'operation\s*:\s*"([^"]+)"', body)
    if compact.startswith(("{Err(crate::Error::Unsupported{", "{Err(Error::Unsupported{")):
        return "Unsupported", operation[1]
    if "control.check()?;" in compact and compact.endswith('",})}'):
        if "::Unsupported{" in compact:
            return "checked Unsupported", operation[1]
    if compact == "{Err(crate::Error::PermissionDenied)}":
        return "PermissionDenied", ""
    if key in SPECIAL:
        return "other default", SPECIAL[key]
    raise ValueError(f"Unreviewed default: {key}: {body}")


def linked(row):
    return f"[{Path(row['file']).name}:{row['line']}](https://github.com/MoSurge/OntoBase/blob/{REVISIONS['candidate']}/{row['file']}#L{row['line']})"


def versions(available):
    return next(tag for tag, exists in available.items() if exists)


def emit(data, destination):
    by_rev = {tag: main_items(rows) for tag, rows in data.items()}
    items = by_rev["candidate"]
    methods = {tag: {f"{name}.{m['name']}": m for name, row in catalog.items()
                     if row["kind"] == "trait" for m in row["details"]["methods"]}
               for tag, catalog in by_rev.items()}
    rows = []
    calls = []
    catalog_md = ["# Public type inventory", "", "Paths are consumer paths in `ontobase_traits`, except for the `ontobase_runtime` builder. First appearance refers to the three sampled trees. Fields, variant payloads, derives, method signatures, concrete trait impls and default bodies are in [inventory.json](inventory.json).", "",
                  "| Public item | Kind | Freeze decision | First sampled | Source |",
                  "| --- | --- | --- | --- | --- |"]
    method_md = ["# Plugin and auxiliary trait methods", "", "Each row identifies its declaring trait. Exact parameter and return types, asyncness, bounds and complete authored default bodies are in [inventory.json](inventory.json). Required methods have no default behavior. A default capability error returns before any plugin call unless explicitly marked as checking action control.", "",
                 "| Trait and method | First sampled | Default | Operation or behavior | Source |",
                 "| --- | --- | --- | --- | --- |"]
    for key, row in sorted(items.items()):
        first = versions({tag:key in ix for tag, ix in by_rev.items()})
        decision = classify(key, row)
        rows.append(dict(row, path=key, stability=decision, first_sampled=first))
        catalog_md.append(f"| `{key}` | {row['kind']} | {decision} | {first} | {linked(row)} |")
        for method in row["details"].get("methods", []):
            name = key + "." + method["name"]
            first_method = versions({tag:name in ix for tag, ix in methods.items()})
            mode, detail = default(method, name)
            caller = dict(row, line=method["line"])
            changed = {tag: (m["body"] != method["body"]) for tag, ix in methods.items()
                       if (m := ix.get(name)) is not None and tag != "candidate"}
            calls.append(dict(name=name, first_sampled=first_method, mode=mode,
                              operation_or_behavior=detail, default_differs_from=changed))
            method_md.append(f"| `{name}` | {first_method} | {mode} | {detail} | {linked(caller)} |")
    other = [r for r in data["candidate"] if r["kind"] in {"impl","use"}
             and (r["file"] != BUILDER or r["name"] == "OntoBaseBuilder")]
    absent = sorted(set(by_rev["v0.2"]) - set(items))
    lost_methods = sorted(set(methods["v0.2"]) - set(methods["candidate"]))
    count = lambda xs: dict(sorted(Counter(xs).items()))
    cohorts = {tag: count(c["mode"] for c in calls if c["first_sampled"] == tag) for tag in REVISIONS}
    old = by_rev["v0.2"]
    changed_records = sorted(k for k in old.keys() & items.keys() if old[k]["kind"] != "trait"
                             and old[k]["details"] != items[k]["details"])
    changed_sigs = sorted(k for k in methods["v0.2"].keys() & methods["candidate"].keys()
                          if methods["v0.2"][k]["signature"] != methods["candidate"][k]["signature"])
    summary = {"revisions":REVISIONS, "items_by_kind": count(r["kind"] for r in rows),
               "methods_by_first_sampled_and_mode":cohorts,
               "classification":count(r["stability"] for r in rows),
               "trait_methods":len(calls), "method_modes":count(c["mode"] for c in calls),
               "trait_input_output_signature_changes_since_v02":changed_sigs,
               "changed_nontrait_item_definitions_since_v02":changed_records,
               "v02_absent_item_names":absent, "v02_absent_trait_method_names":lost_methods,
               "v03_trait_methods":[c["name"] for c in calls if c["first_sampled"]=="candidate"],
               "v02_method_body_changes":[c["name"] for c in calls if c["default_differs_from"].get("v0.2")]}
    for name, content in [("items.md","\n".join(catalog_md)),("methods.md","\n".join(method_md)),
            ("summary.json",json.dumps(summary,indent=2)),
            ("inventory.json", json.dumps({"items":rows,"methods":calls,"reexports_and_implementations":other},indent=2))]:
        (destination/name).write_text(content+"\n", encoding="utf-8", newline="\n")
    print(json.dumps(summary,indent=2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", default=REVISIONS["candidate"])
    parser.add_argument("--output", type=Path, default=HERE)
    args = parser.parse_args()
    REVISIONS["candidate"] = output(["git", "rev-parse", "--verify", args.candidate + "^{commit}"],
                                    ROOT, encoding="utf-8").strip()
    args.output.mkdir(parents=True, exist_ok=True)
    scratch = ROOT / "target/s15-traits-audit"
    scratch.mkdir(parents=True,exist_ok=True)
    locked = tomllib.loads(output(["git","show",REVISIONS["candidate"]+":Cargo.lock"],ROOT,encoding="utf-8"))
    registry = {(p["name"],p["version"]):p["checksum"] for p in locked["package"] if "source" in p}
    with tempfile.TemporaryDirectory(dir=scratch) as t:
        pack = Path(t)
        (pack/"src").mkdir()
        shutil.copyfile(HERE/"extract.rs",pack/"src/main.rs")
        (pack/"Cargo.toml").write_text("""[workspace]
[package]
name = "s15-api-inventory"
version = "0.0.0"
edition = "2024"
publish = false
[dependencies]
syn = {version="=2.0.119",features=["full"]}
quote = "=1.0.47"
serde_json = "=1.0.154"
proc-macro2 = {version="=1.0.107",features=["span-locations"]}
""", encoding="utf-8")
        (pack/"Cargo.lock").write_bytes(output(["git","show",REVISIONS["candidate"]+":Cargo.lock"],ROOT))
        env=dict(os.environ,CARGO_TARGET_DIR=str(scratch/"build"),CARGO_INCREMENTAL="0")
        subprocess.run(["cargo","+1.90.0","metadata","--offline","--format-version","1"],cwd=pack,env=env,stdout=subprocess.DEVNULL,check=True)
        inputs = tomllib.loads((pack/"Cargo.lock").read_text(encoding="utf-8"))["package"]
        for p in inputs:
            if "source" in p and registry.get((p["name"],p["version"])) != p["checksum"]:
                raise ValueError(f"non-product registry input: {p['name']}")
        subprocess.run(["cargo","+1.90.0","build","--offline","--locked"],cwd=pack,env=env,check=True)
        tool=scratch/"build/debug"/("s15-api-inventory.exe" if os.name=="nt" else "s15-api-inventory")
        emit(trees(pack, tool), args.output)


if __name__ == "__main__":
    main()
