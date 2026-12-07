"""Build the independent trait consumer with MSRV and compare all visitor bytes."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import tomllib


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[5]
TARGET = ROOT / "target/s15-contracts"
CARGO = ["cargo", "+1.90.0"]


def frame(b):
    return struct.pack(">Q", len(b)) + b


def expected_vectors():
    # Independent of the Rust crate. Encode the published fixture fields
    # using standard integer packing and explicit on-wire tags.
    previous = bytes(range(32))
    fact_id = bytes.fromhex("0312340102030405")
    subject = bytes.fromhex("0112340102030406")
    predicate = bytes.fromhex("89abcdef")
    value = bytes.fromhex("107ffffffffffffffe")
    tags = struct.pack(">Q", 2) + frame(b"a") + frame(b"z")
    header = previous + bytes.fromhex("01020304050607081122334455667788")

    def change(op, kind, trust, closed, identifier=fact_id):
        return b"".join([
            bytes([op, kind, trust]), bytes.fromhex("1234"), identifier, subject, predicate, frame(value),
            (struct.pack(">qBq", -3, 1, 5) if closed else struct.pack(">qB", -(2**63), 0)),
            frame("α".encode()), tags, bytes.fromhex("3800"),
            (bytes.fromhex("010102030405060708") if closed else b"\x00"),
        ])

    first = change(0, 0, 1, True)
    second = change(1, 1, 2, False)
    stated = header + first + second
    vectors = {"metadata_only": header, "stated": stated, "reversed_changes": header + second + first,
               "no_rdf": stated}
    for name, term in [("rdf_01", '"01"^^<http://www.w3.org/2001/XMLSchema#integer>'),
                       ("rdf_1", '"1"^^<http://www.w3.org/2001/XMLSchema#integer>'),
                       ("rdf_double", '"1"^^<http://www.w3.org/2001/XMLSchema#double>')]:
        vectors[name] = stated + b"OntoBase/RDF/members/1" + struct.pack(">Q", 1) + change(1, 1, 0, False) + frame(term.encode())
    pair_header = stated + b"OntoBase/RDF/members/1" + struct.pack(">Q", 2)
    double = change(1, 1, 0, False) + frame(b'"1"^^<http://www.w3.org/2001/XMLSchema#double>')
    extra = change(0, 0, 1, True, bytes.fromhex("0312340102030407")) + frame(b"<urn:fixture:source>")
    vectors["ordered_rdf_members"] = pair_header + double + extra
    vectors["reversed_rdf_members"] = pair_header + extra + double
    vectors["inferred_allocation"] = b"OntoBase inferred identity v1" + previous + subject + predicate + frame(value) + fact_id
    bundle = b"OntoBase/bundle-root/1" + bytes.fromhex("1234") + frame("β".encode())
    bundle += struct.pack(">QQQQ", 5, 9, 3, 7) + bytes([0x55]) * 32 + struct.pack(">Q", 9)
    bundle += struct.pack(">BQ", 0, 8) + b"".join(bytes([i])*32 for i in range(1, 9))
    for i in range(1, 9):
        bundle += bytes([i]) + bytes([i])*32 + struct.pack(">Q", i)
        if i == 1:
            bundle += bytes([0xab])*32 + bytes.fromhex("01020304")
        bundle += bytes(8)
    vectors["bundle_root"] = bundle
    return vectors


def logged(command, work, env, filename, expect=0):
    result = subprocess.run(command, cwd=work, env=env, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace")
    raw = "$ " + subprocess.list2cmdline(command) + "\n" + result.stdout + f"\nexit_code={result.returncode}\n"
    (HERE/filename).write_text(raw.replace(str(ROOT), "<repo>"), encoding="utf-8", newline="\n")
    if result.returncode != expect:
        raise RuntimeError(f"{filename} returned {result.returncode}, expected {expect}")
    return result.stdout


def registry(lock):
    return {(p["name"], p["version"]): p["checksum"] for p in tomllib.loads(lock.read_text(encoding="utf-8"))["package"]
            if p.get("source","").startswith("registry+")}


def main():
    TARGET.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, CARGO_TARGET_DIR=str(TARGET/"build"), CARGO_INCREMENTAL="0",
               CARGO_PROFILE_TEST_DEBUG="0", CARGO_PROFILE_DEV_DEBUG="0", CARGO_TERM_COLOR="never")
    head = subprocess.check_output(["git","rev-parse","HEAD"], cwd=ROOT, text=True).strip()
    with tempfile.TemporaryDirectory(dir=TARGET) as scratch:
        work = Path(scratch)
        src = work / "src"
        (src/"bin").mkdir(parents=True)
        (work/"Cargo.toml").write_text(f'''[package]
name="s15-plugin-consumer"
version="0.0.0"
edition="2024"
rust-version="1.90"
publish=false
[workspace]
resolver="3"
[dependencies]
ontobase-traits={{path={json.dumps(str(ROOT / "crates/ontobase-traits"))}}}
blake3="1"
serde="1"
serde_json="1"
''', encoding="utf-8")
        shutil.copyfile(ROOT/"Cargo.lock", work/"Cargo.lock")
        shutil.copyfile(HERE/"consumer.rs", src/"main.rs")
        run = logged(CARGO + ["run","--offline","--bin","s15-plugin-consumer"], work, env, "consumer.log")
        allowed = registry(ROOT/"Cargo.lock")
        dependencies = registry(work/"Cargo.lock")
        assert all(allowed.get(k) == v for k,v in dependencies.items())
        assert len(allowed) == 421
        expected = expected_vectors()
        actual = {}
        for line in run.splitlines():
            if line.startswith("vector "):
                _, name, byte_hex, digest = line.split()
                raw = bytes.fromhex(byte_hex)
                assert raw == expected[name], name
                assert name not in actual
                actual[name] = {"bytes": len(raw), "blake3_256": digest, "sha256": hashlib.sha256(raw).hexdigest()}
        assert set(actual) == set(expected)
        expected_hashes = json.loads((HERE/"expected-blake3.json").read_text(encoding="utf-8"))
        assert {name: vector["blake3_256"] for name, vector in actual.items()} == expected_hashes
        for text in ["dyn_Send_Sync=10 core=6 auxiliary=4", "root_reorder=identical",
                     "incorrect_tenant_or_length_or_reference=3/3",
                     "receipt_key_dimensions=6/6 lease_identity=3/3 approval_issuer=2/2"]:
            assert text in run

        # Each call supplies a static input, so a borrowed Deserialize<'static>
        # implementation would also compile. String is the harness positive.
        kinds = ["String", "ApprovalAuthority", "TrustedApproval", "WriteLease"]
        for kind in kinds:
            typ = kind if kind == "String" else "ontobase_traits::" + kind
            unit = (
                "fn decode<T: serde::Deserialize<'static>>(b: &'static [u8]) -> serde_json::Result<T> "
                "{ serde_json::from_slice(b) }\n"
                f'fn main() {{ let _ = decode::<{typ}>(br#""approved""#); }}\n'
            )
            (src/"bin"/"decode.rs").write_text(unit, encoding="utf-8")
            output = logged(CARGO+["check","--locked","--offline","--bin","decode","--message-format=short"],
                            work, env, f"deserialize-{kind}.log", 0 if kind == "String" else 101)
            if kind != "String":
                errors = [line for line in output.splitlines() if "error[" in line]
                assert len(errors) == 1 and all(s in errors[0] for s in ("E0277",kind,"Deserialize")), errors
        report = {"revision":head, "rust":subprocess.check_output(["rustc","+1.90.0","-V"],text=True).strip(),
                  "reference":"Python struct big-endian byte-for-byte", "registry_packages":len(dependencies),
                  "registry_packages_outside_product_lock":0, "vectors":actual,
                  "dyn_send_sync":{"core":6,"auxiliary":4},
                  "wire_parse":{"compiled":["String"],"expected_E0277":kinds[1:]},
                  "receipt_dimensions":6, "lease_identity_checks":3, "approval_issuer_checks":2, "exit_code":0}
        (HERE/"consumer.json").write_text(json.dumps(report, indent=2)+"\n", encoding="utf-8", newline="\n")
        print(f"dyn=10/10 vectors={len(actual)}/{len(expected)} serde=1 positive, 3 expected E0277")


if __name__ == "__main__":
    if not __debug__:
        sys.exit("Remove -O so evidence assertions execute")
    main()
