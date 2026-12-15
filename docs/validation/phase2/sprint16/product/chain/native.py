"""Reproduce the Stage 2 retrieval controls from a frozen, read-only archive.

Usage from the workspace root: python -B path/to/native.py --archive ../Archive NAME
NAME=legacy|prepare|run|idle. Generated inputs, manifests and databases stay
in target/s16-chain; shared Release builds use target/s16-build. run and idle
require prepare. No model generation in this test.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tomllib

ROOT = Path.cwd()
HERE = Path(__file__).resolve().parent
TMP = ROOT/"target/s16-chain"
ENV = dict(os.environ, CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_TEST_DEBUG="0",
           CARGO_TARGET_DIR=str(ROOT/"target/s16-build"), PYTHONDONTWRITEBYTECODE="1", PYTHONUTF8="1",
           TMP=str(TMP), TEMP=str(TMP), TMPDIR=str(TMP))
BLIND = 160024
DRIVER = "9163514d38b335723654eb730b0bfccd6a7a0654e9ba3ac9e1e7b02a6d6ccd42"
GEN = "d8e3e6bf0b151b64e62fce5c91820cab4cf7b0a9af4e65088f68f64bfe4c9c25"


def sha(p):
    with p.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def dump(path, data):
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2, sort_keys=True)+"\n", encoding="utf8", newline="\n")


def run(args, log, cwd=TMP):
    with (TMP/log).open("w", encoding="utf8") as f:
        subprocess.run(args, cwd=cwd, env=ENV, stdout=f, stderr=subprocess.STDOUT, check=True)


def legacy(archive, repro):
    # Link the exact frozen Rust driver, with no source changes.
    src = repro/"native/src/main.rs"
    cache = archive/"OntoBase-paper-experiments/exp-d/target/release"
    deps = cache/"deps"
    output = TMP/"legacy.exe"
    args = ["rustc", "+1.90.0", "--edition=2024", "-C", "opt-level=3", "-C", "debug-assertions=no",
            "--crate-name", "baseline", "-L", f"dependency={deps}"]
    for out in sorted((cache/"build").glob("*/output")):
        for line in out.read_text(encoding="utf8").splitlines():
            if line.startswith("cargo:rustc-link-search=native="):
                args += ["-L", line.split("=", 1)[1]]
    hashes = {}
    for package in tomllib.loads((repro/"native/Cargo.toml").read_text())["dependencies"]:
        name = package.replace("-", "_")
        [lib] = list(deps.glob(f"lib{name}-*.rlib"))
        args += ["--extern", f"{name}={lib}"]
        hashes[lib.name] = sha(lib)
    run(args + [str(src), "-o", str(output)], "legacy-build.log")
    dump(TMP/"legacy.json", {"sha256": sha(output), "rlibs": hashes, "src": sha(src)})
    run([str(output), str(repro/"dataset"), str(TMP/"legacy")], "legacy-run.log")



def replace(s, before, after):
    assert s.count(before) == 1, before
    return s.replace(before, after)


def adapt(repro):
    # Keep the frozen history walk, weights, filters, PPR and audit in the timed path.
    # Only the named replacements below change the driver. Neither generator nor
    # oracle file is an input to the retrieval executable.
    code = (repro/"native/src/main.rs").read_text(encoding="utf8")
    code = replace(code, "// OntoBench retrieval, built only against the frozen v0.3.1 public Rust API.", "mod hints;")
    code = replace(code, "struct Question {", "struct Question {\n    text: String,")
    code = replace(code, "assert_eq!(corpus.seed, 42);", 'let stable = std::env::var("DOMAIN")? == "stable";')
    code = replace(code, "struct ReadOnly(BranchName);", "struct ReadOnly(BranchName, bool);")
    code = replace(code, "impl SecurityEvaluator for ReadOnly {", '''impl SecurityEvaluator for ReadOnly {
    async fn memory_access_domain(&self, ctx: &AuthContext) -> Result<Option<Bytes>> {
        self.authorize_rdf_scope(ctx).await?;
        Ok(self.1.then(|| Bytes::from_static(b"stage2-static-namespace-tags-v1")))
    }''')
    code = replace(code, 'ReadOnly(branch.clone())', 'ReadOnly(branch.clone(), stable)')
    code = replace(code, '    predicates: Vec<PredId>,', '''    predicates: Vec<PredId>,
    schema_labels: BTreeMap<PredId,String>,''')
    code = replace(code, '            predicates,\n            commits,', '''            predicates,
            schema_labels: props.into_iter().map(|(k,v)| (v,k)).collect(),
            commits,''')
    code = replace(code, '"seed":42', '"seed":corpus.seed')
    code = replace(code, '        let engine = db.query_engine', '''        let generation = Arc::new(std::sync::atomic::AtomicU64::new(1));
        // No policy writes occur in this isolated read-only process. Register both
        // slots even for the evaluator returning None and assert no entries appear.
        for slot in [0,1] {
            let mut domain=AuthContext {
                principal:"reader".into(), namespace:"public".into(), policy_tags: Default::default(),
                snapshot:SnapshotView {branch:branch.clone(), commit:head, valid_at:None},
            };
            if slot==1 { domain.policy_tags.insert("private".into()); }
            db.enable_view_cache(slot, &domain, ontobase_query::CacheMode::Projection, generation.clone())?;
        }
        let engine = db.query_engine''')
    code = replace(code, '        let tic = Instant::now();', '''        let slot=usize::from(q.role=="privileged");
        let (prev_hits,prev_fills)=self.db.view_cache_stats(slot);
        let tic = Instant::now();''')
    code = replace(code, '        let mut observed = BTreeSet::new();', '''        let mut observed = BTreeSet::new();
        let mut disclosed = BTreeSet::new();''')
    code = replace(code, '            assert!(observed.insert(i));', '''            assert!(observed.insert(i));
            disclosed.insert(PredId::new(u32::try_from(item["edge"][1].as_u64().ok_or("bad label")?)?));''')
    code = replace(code, '            let clock = Instant::now();', '''            for hints in [false,true] {
            let clock = Instant::now();''')
    code = replace(code, '            let tree = graph.pcst(anchor, &rank, cap)?;', '''            let plan = if hints {
                hints::plan(&q.text, disclosed.iter().map(|p| (self.schema_labels[p].as_str(), *p)))
            } else {
                Default::default()
            };
            let choice = graph.retrieve_evidence(anchor, &rank, cap, &plan)?;
            let tree = choice.context;
            let mut priority=Vec::new();
            for path in choice.chains {
                let mut chain=Vec::new();
                for (s,p,o) in path {
                    let i = self.triples[&(num(s),p.get(),num(o))];
                    assert!(visible.contains(&i));
                    if !priority.contains(&i) { priority.push(i); }
                    chain.push(&self.corpus.docs[i].id);
                }
                assert!(!chain.is_empty());
            }''')
    code = replace(code, '            while !pool.is_empty() {', '''            let reserved=priority.len();
            let mut first=priority.into_iter();
            while !pool.is_empty() {
                let forced=first.next();''')
    code = replace(code, '                    .filter_map(|&i| {', '''                    .filter_map(|&i| {
                        if forced.is_some_and(|j| i != j) { return None; }''')
    code = replace(code, '            let latency_ms = shared_ms + audit_ms + took(clock);', '''            assert!(first.next().is_none());
            let latency_ms = shared_ms + audit_ms + took(clock);
            let (hits,fills)=self.db.view_cache_stats(slot);''')
    code = replace(code, '{"id":q.id,"budget":budget,', '''{"id":q.id,"budget":budget, "hints":hints,"reserved":reserved,
                "goals":plan.goals.len(), "hits":hits-prev_hits, "fills":fills-prev_fills,''')
    code = replace(code, "        Ok(rows)", "        }\n        Ok(rows)")
    return code


def prepare(repro):
    src = TMP/"stage2/src"
    src.mkdir(exist_ok=True, parents=True)
    (src/"main.rs").write_text(adapt(repro), encoding="utf8", newline="\n")
    (src/"hints.rs").write_bytes((HERE/"hints.rs").read_bytes())
    cargo = (repro/"native/Cargo.toml").read_text().replace("../../src/OntoBase/crates/", "../../../crates/")
    cargo = cargo.replace(', version="=0.3.1"', '')
    (src.parent/"Cargo.toml").write_text(cargo, encoding="utf8", newline="\n")
    (src.parent/"Cargo.lock").write_bytes((ROOT/"Cargo.lock").read_bytes())
    run(["cargo","+1.90.0","build","--offline","--release","--manifest-path", str(src.parent/"Cargo.toml")], "native-build.log")
    def registry(path):
        return sorted((p["name"],p["version"],p["source"],p["checksum"])
                      for p in tomllib.loads(path.read_text())["package"] if "source" in p)
    assert set(registry(src.parent/"Cargo.lock")).issubset(registry(ROOT/"Cargo.lock"))
    binary = ROOT/"target/s16-build/release/stage2-native.exe"
    dump(TMP/"freeze.json", {
        "blind_seed":BLIND, "v031_source":DRIVER, "generator":GEN, "hints":sha(src/"hints.rs"),
        "adapted":sha(src/"main.rs"),"binary":sha(binary),
        "product":{p.relative_to(ROOT).as_posix():sha(p) for p in
                   [ROOT/"crates/ontobase-query/src/retrieval.rs",
                    ROOT/"crates/ontobase-query/src/retrieval/pcst.rs",
                    ROOT/"crates/ontobase-query/src/retrieval/pcst/chain.rs"]}})
    new = TMP/"blind"
    if not new.exists():
        new.mkdir()
        # Regenerate identities, distributions of registry fields, links, dense
        # vectors and document order. The embedding map is still fixed at seed 42.
        generator = (repro/"dataset/corpus.py").read_text(encoding="utf8")
        generator = replace(generator, "SEED=42", f"SEED={BLIND}")
        generator = replace(generator, "return dict(seed=42", "return dict(seed=SEED")
        (new/"corpus.py").write_text(generator, encoding="utf8", newline="\n")
        run([sys.executable,"-B",str(new/"corpus.py")], "generate.log", new)


def measure(repro, idle=False, pinned=False):
    binary = ROOT/"target/s16-build/release/stage2-native.exe"
    assert sha(binary) == json.loads((TMP/"freeze.json").read_bytes())["binary"]
    for mode in (("stable",) if idle else ("stable", "none")):
        for name, dataset in [("frozen", repro/"dataset"), ("blind", TMP/"blind")]:
            ENV["DOMAIN"] = mode
            label = ("pinned-" if pinned else "idle-" if idle else "") + f"{name}-{mode}"
            run([str(binary), str(dataset), str(TMP/label)], f"{label}.log")


def main():
    if not __debug__:
        raise RuntimeError("assertions required")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", type=Path, default=Path("../Archive"))
    parser.add_argument("--affinity", type=lambda value: int(value,0))
    parser.add_argument("mode", choices=("legacy", "prepare", "run", "idle"))
    args = parser.parse_args()
    archive = args.archive.resolve()
    repro = archive/"OntoBase-paper-experiments/baremetal-stage2/repro"
    assert sha(repro/"native/src/main.rs") == DRIVER
    assert sha(repro/"dataset/corpus.py") == GEN
    TMP.mkdir(exist_ok=True)
    if args.mode == "legacy":
        legacy(archive, repro)
    elif args.mode == "prepare":
        prepare(repro)
    else:
        if args.affinity is not None:
            import ctypes
            assert os.name=="nt" and args.mode=="idle"
            # Apply only to this test launcher and the children it will spawn.
            # Normal priority, no changes to any unrelated or system process.
            win = ctypes.WinDLL("kernel32",use_last_error=True)
            current = ctypes.c_void_p(-1)
            mask = ctypes.c_size_t(args.affinity)
            if not win.SetProcessAffinityMask(current,mask):
                raise ctypes.WinError(ctypes.get_last_error())
            actual = ctypes.c_size_t()
            system = ctypes.c_size_t()
            assert win.GetProcessAffinityMask(current,ctypes.byref(actual),ctypes.byref(system))
            assert actual.value==args.affinity
            dump(TMP/"affinity.json",{"requested":args.affinity,"launcher":actual.value,
                  "system":system.value,"priority":"normal"})
        measure(repro, args.mode=="idle", args.affinity is not None)


if __name__ == "__main__":
    main()
