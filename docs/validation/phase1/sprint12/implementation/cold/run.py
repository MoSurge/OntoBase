"""Generate a native three-generation archive and read it with upstream Iceberg Java."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
ROOT = next(path for path in HERE.parents if (path / "Cargo.lock").is_file())
READER = HERE.parents[1] / "fixture-review" / "table-reader"


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--profile", choices=["ci", "release"], default="ci")
    p.add_argument("--output", type=Path, default=ROOT / "target/s12-fixtures/cold-validation")
    p.add_argument("--tools", type=Path, default=ROOT / "target/s12-fixtures/table-reader")
    p.add_argument("--jdk", type=Path)
    p.add_argument("--official-warm-reader", type=Path,
                   help="also validate both published Vortex blocks with the independent 0.69.0 reader")
    args = p.parse_args()
    tools = args.tools.resolve()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ)
    env["CARGO_INCREMENTAL"] = "0"
    warm_reader = args.official_warm_reader
    if warm_reader is None and "ONTOBASE_VORTEX_READER_TARGET" in env:
        exe = "official-vortex-reader.exe" if os.name == "nt" else "official-vortex-reader"
        warm_reader = Path(env["ONTOBASE_VORTEX_READER_TARGET"]) / "debug" / exe
        if not warm_reader.is_file():
            p.error("the configured official Vortex reader has not been built")
    if args.jdk:
        jdk = args.jdk
    else:
        jdk = next((d for d in sorted(tools.glob("jdk*")) if d.is_dir()), None)
        if jdk is None and "JAVA_HOME" in env:
            jdk = Path(env["JAVA_HOME"])
    if jdk is None:
        p.error("supply --jdk for an installed JDK 21")
    jars = []
    for dep in json.loads((READER / "jars.json").read_text(encoding="utf8")):
        path = tools / dep["file"]
        with path.open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != dep["sha256"]:
                raise ValueError(f"incorrect upstream jar: {path.name}")
        jars.append(str(path))

    def run(name, cmd):
        with (out / name).open("w", encoding="utf8") as log:
            print("$", subprocess.list2cmdline([str(x) for x in cmd]), file=log, flush=True)
            started = time.perf_counter()
            result = subprocess.run(cmd, cwd=ROOT, env=env, stdout=log, stderr=subprocess.STDOUT)
            print(f"elapsed_seconds={time.perf_counter() - started:.6f}", file=log)
            print("exit=" + str(result.returncode), file=log)
        result.check_returncode()
        if list(cmd[:3]) == ["cargo", "+1.90.0", "test"] and not re.search(
                r"test result: ok\. [1-9]\d* passed", (out/name).read_text(encoding="utf8")):
            raise AssertionError(f"no matching product tests ran for {name}")

    profile = ["--release"] if args.profile == "release" else []
    with tempfile.TemporaryDirectory(dir=out) as scratch:
        work = Path(scratch)
        env["ONTOBASE_TEST_LAKE_OUTPUT"] = str(work / "db")
        run("storage.log", ["cargo", "+1.90.0", "test", "--locked", *profile, "-p", "ontobase-storage-local",
                             "--lib", "lake::", "--", "--nocapture"])
        run("runtime.log", ["cargo", "+1.90.0", "test", "--locked", *profile, "-p", "ontobase-runtime",
                             "--test", "week14", "sprint12_lake", "--", "--nocapture"])
        roots = re.findall(r"source_epoch=\d+ table_snapshots=[\d,]+ root=([0-9a-f]{64})",
                           (out / "runtime.log").read_text(encoding="utf8"))
        if len(roots) != 3:
            raise ValueError("expected exactly three catalog publications")
        table = work / "db" / "lake" / roots[-1] / "standard"
        for name in ("objects_shredded", "facts_stated", "facts_inferred"):
            data = table / name / "data"
            shutil.copyfile(next(data.glob("*.parquet")), data / "unlisted.parquet")
        classes = work / "classes"
        classes.mkdir()
        java = jdk.resolve() / "bin"
        run("java-version.log", [java / "java", "-version"])
        run("javac.log", [java / "javac", "-cp", os.pathsep.join(jars), "-d", classes, HERE / "ReadLake.java", HERE / "ReadDelivery.java", HERE / "ReadPromotion.java"])
        run("iceberg.log", [java / "java", "-Dfile.encoding=UTF-8", "-Dorg.slf4j.simpleLogger.defaultLogLevel=warn",
                            "-cp", os.pathsep.join([str(classes), *jars]), "ReadLake", table,
                            *[work / "db" / "lake" / root / "standard" for root in roots]])
        env["ONTOBASE_TEST_RESTORED_LAKE_OUTPUT"] = str(work / "restored")
        run("bundle-lake.log", ["cargo", "+1.90.0", "test", "--locked", *profile, "-p", "ontobase-runtime",
                                "--test", "week14", "bundle_lake_reopens_all_publications_after_source_removal",
                                "--", "--nocapture"])
        roots = re.findall(r"restored_lake_root=([0-9a-f]{64})", (out / "bundle-lake.log").read_text(encoding="utf8"))
        if len(roots) != 1:
            raise ValueError("expected one reopened, relocated lake after removing its source")
        relocated = work / "restored" / "lake" / roots[0] / "standard"
        # Select the three catalogs of this one authorization domain. The JVM loads
        # the bound table metadata file and resolves its Avro manifests for every scan.
        domain = json.loads((relocated / "alignment.json").read_bytes())["authorization-domain"]
        heads = {}
        for catalog in relocated.parent.parent.glob("*/standard/archive.json"):
            index = json.loads(catalog.read_bytes())
            if index["authorization-domain"] == domain:
                ordinal = len(index["tables"][0])
                if ordinal in heads:
                    raise ValueError("duplicate catalog generation in restored domain")
                heads[ordinal] = catalog.parent
        if set(heads) != {1, 2, 3}:
            raise ValueError("incomplete restored aligned views")
        for name in ("objects_shredded", "facts_stated", "facts_inferred"):
            data = relocated / name / "data"
            shutil.copyfile(next(data.glob("*.parquet")), data / "unlisted.parquet")
        run("restored-iceberg.log", [java / "java", "-Dfile.encoding=UTF-8", "-Dorg.slf4j.simpleLogger.defaultLogLevel=warn",
                                      "-cp", os.pathsep.join([str(classes), *jars]), "ReadLake", relocated,
                                      *[heads[i] for i in (1, 2, 3)]])
        delivered = work / "delivered"
        promotion = work / "promotion"
        promotion.mkdir()
        run("core-promotion.log", ["cargo", "+1.90.0", "test", "--locked", *profile, "-p", "ontobase-cli-sdk",
                                   "--test", "catalog_diff", "declared_types_only_promote", "--", "--nocapture"])
        # Keep the product tree frozen. Build the fixture with the public SDK in a
        # separate transient Cargo workspace using the same locked registry versions.
        consumer = work / "consumer"
        consumer.mkdir()
        deps = ["ontobase-cli-sdk", "ontobase-id", "ontobase-metamodel", "ontobase-traits"]
        dep_paths = "\n".join(f'{name} = {{ path = {json.dumps(str(ROOT / "crates" / name))} }}' for name in deps)
        (consumer / "Cargo.toml").write_text(
            '[workspace]\nresolver = "3"\n[package]\nname = "lake-external-consumer"\nversion = "0.1.0"\n'
            'edition = "2024"\nrust-version = "1.90.0"\n[[bin]]\nname = "make-promotion"\npath = "MakePromotion.rs"\n'
            '[dependencies]\ntokio = { version = "=1.54.1", default-features = false, features = ["rt","time"] }\n'
            + dep_paths + "\n", encoding="utf8")
        shutil.copyfile(ROOT / "Cargo.lock", consumer / "Cargo.lock")
        shutil.copyfile(HERE / "MakePromotion.rs", consumer / "MakePromotion.rs")
        target = Path(env.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
        run("external-core-writer.log", ["cargo", "+1.90.0", "run", "--offline", *profile, "--target-dir", target,
                                        "--manifest-path", consumer / "Cargo.toml", "--", promotion])
        cli = target / ("release" if profile else "debug") / ("ontobase.exe" if os.name == "nt" else "ontobase")
        if not cli.is_file():
            run("build-cli.log", ["cargo", "+1.90.0", "build", "--locked", *profile, "-p", "ontobase-cli-sdk", "--bin", "ontobase"])
        run("puffin-scopes.log", [sys.executable, HERE / "PuffinBindings.py", "--cli", cli, "--fixture", promotion])
        run("core-iceberg.log", [java / "java", "-Dfile.encoding=UTF-8", "-Dorg.slf4j.simpleLogger.defaultLogLevel=warn",
                                 "-cp", os.pathsep.join([str(classes), *jars]), "ReadPromotion", promotion])
        if warm_reader:
            run("core-vortex.log", [warm_reader.resolve(), "--promotion", promotion])
        env["ONTOBASE_TEST_DELIVERED_LAKE_OUTPUT"] = str(delivered)
        run("lake-delivery.log", ["cargo", "+1.90.0", "test", "--locked", *profile, "-p", "ontobase-cli-sdk",
                                  "--test", "catalog_diff", "lake_only_delivery_without_backup_rights", "--", "--nocapture"])
        run("delivered-iceberg.log", [java / "java", "-Dfile.encoding=UTF-8", "-Dorg.slf4j.simpleLogger.defaultLogLevel=warn",
                                     "-cp", os.pathsep.join([str(classes), *jars]), "ReadDelivery", delivered])
        inputs = []
        for f in sorted(table.rglob("*")):
            if f.is_file():
                with f.open("rb") as stream:
                    inputs.append({"file": f.relative_to(table).as_posix(), "bytes": f.stat().st_size,
                                   "sha256": hashlib.file_digest(stream, "sha256").hexdigest()})
        (out / "inputs.json").write_text(json.dumps(inputs, indent=2)+"\n", encoding="utf8")


if __name__ == "__main__":
    main()
