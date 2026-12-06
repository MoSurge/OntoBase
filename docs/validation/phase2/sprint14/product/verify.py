"""Verify the retained release, packaging, governance and upgrade denominators."""
import json
from pathlib import Path
import re

HERE = Path(__file__).resolve().parent
SOURCE = "2b9e74807c71a864254350fcd62e2918e5d8905b"
WINDOWS_ARTIFACTS = {
    "ontobase.exe": "ae1cb6f3ed5b7ce6aa37f3a8ee53f5144442a85a9e53d7701d2e4dd54250a439",
    "ontobase-0.2.0-cp310-abi3-win_amd64.whl": "a97343bb293c0e9a3f16867d07ca889922711826045ebe86883e393971c1f187",
}
WINDOWS_CPYTHON = ["3.11.9", "3.12.10", "3.13.2", "3.14.10", "3.15.2"]
LINUX_CPYTHON = ["3.11.18", "3.12.16", "3.13.18", "3.14.10", "3.15.2"]
LINUX_ARTIFACTS = {
    "ontobase-x86_64-unknown-linux-gnu": "615255f62c131d0f580d2f9f28f04e9bc46362ca4fa1fcf23e6b5aec4641d23b",
    "ontobase-0.2.0-cp310-abi3-manylinux_2_28_x86_64.whl": "35aa7a7bede5b77aa965a330cd4fef6decb63812da3637dc31d1a11abe32e1aa",
}


def read(path):
    return (HERE / path).read_text(encoding="utf-8")


def load(path):
    return json.loads(read(path))


def wheel_matrix(platform, upgrade):
    if platform == "windows":
        revision = SOURCE[:7]
        matrix, versions, digests = f"windows/{revision}", WINDOWS_CPYTHON, WINDOWS_ARTIFACTS
        abi = r"win-amd64 .*_native\.pyd"
        build = read(f"windows/{revision}-build.log")
        assert build.splitlines()[0] == f"source={SOURCE} profile=dev target=x86_64-pc-windows-msvc toolchain=1.90.0"
        assert build.rstrip().endswith("exit=0")
        for name, digest in digests.items():
            assert re.search(rf"^Hash\s+: {digest.upper()}\nPath\s+: [^\n]+[\\/]{re.escape(name)}$", build, re.M), name
    else:
        matrix, versions, digests = "linux/final", LINUX_CPYTHON, LINUX_ARTIFACTS
        abi = r"linux-x86_64 .*_native\.abi3\.so"
        env = read(f"{matrix}/environment.txt").splitlines()
        assert f"source={SOURCE}" in env and "release: 1.90.0" in env and "glibc 2.28" in env
        build = read(f"{matrix}/native.txt")
        assert "Finished `release` profile" in build and build.rstrip().endswith("exit=0")
    for name, digest in digests.items():
        key = "candidate_wheel_sha256" if name.endswith(".whl") else "candidate_cli_sha256"
        assert upgrade[key] == digest, (platform, name)
    for version in versions:
        minor = version.rsplit(".", 1)[0]
        cell = read(f"{matrix}/{minor}.log")
        headers = dict(re.findall(r"^(\S+) sha256=([0-9a-f]{64})$", cell, re.M))
        assert headers == digests, (platform, minor)
        assert re.search(rf"^{re.escape(version)} .* {abi} 0\.2\.0$", cell, re.M), version
        for marker in [
            "typing_contract.py", "check_types.py", "native exports=3 constructors_and_methods=10 drift_rejected=3/3 origin_negative=2/2",
            "static consumer accepted; expected diagnostics 9/9", "w3c.py", "RDF lexical variants=2 formats=3",
            "published_cancellation.py --rdf", "rdf_cancel_before_publish=0_commits rdf_cancel_after_publish=original_receipt reopened_receipt_replays=1 boundaries_passed=2/2",
            "synchronous GIL release, asyncio cancellation", "bundle_cancel_before_publish=0_commits bundle_cancel_after_publish=original_receipt reopened_receipt_replays=1 boundaries_passed=2/2",
        ]:
            assert marker in cell, (minor, marker)
        assert cell.rstrip().endswith("cell_exit=0"), minor
    return {"wheel_matrix": versions, "source": SOURCE, "sha256": digests}


def main():
    report = {}
    gates = ["fmt", "clippy", "deny", "msrv", "test-no-python"]
    fingerprints = set()
    for gate in gates:
        log = read(f"gates/{gate}-final.txt")
        assert log.splitlines()[-1].startswith("exit=0 "), gate
        fingerprints.add(re.search(r"^source_files_sha256=([0-9a-f]{64})$", log, re.M)[1])
    assert len(fingerprints) == 1, fingerprints
    report["windows_gates"] = {gate: 0 for gate in gates}
    report["gate_input_sha256"] = fingerprints.pop()
    tests = re.findall(r"test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored;", read("gates/test-no-python-final.txt"))
    assert tests
    report["workspace_tests"] = dict(zip(("passed", "failed", "ignored"), (sum(map(int, column)) for column in zip(*tests))))
    assert not report["workspace_tests"]["failed"]
    deps = load("gates/dependencies.json")
    assert deps["registry_packages"] == 421 and deps["registry_delta"] == 0
    audit = load("gates/source-audit.json")
    assert audit["production_violations"] == [] and not any(audit["added_tokens"]["production"].values())
    report["registry_packages"] = 421
    report["platforms"] = {}
    for platform, packages, upgrade in [
        ("windows", "gates/windows-packages", "upgrade/windows"),
        ("linux", "linux/final/packages", "linux/final/upgrade"),
    ]:
        archive = load(f"{packages}/results.json")
        vcs = load(f"{packages}/revisions.json")
        assert vcs["checked"] == 11 and vcs["exit_code"] == 0
        assert set(vcs["archives"]) == {entry["name"] for entry in archive["archives"]}
        assert set(vcs["archives"].values()) == {"e62806915c804ed9e50aaf254ddd1014b30fc54b"}
        # Cargo metadata uses an empty allowed-registry list for publish = false.
        assert archive["python_publish"] == [] and archive["registry_packages"] == 421
        archives = archive["archives"]
        names = {entry["name"] for entry in archives}
        assert len(archives) == len(names) == len({x["sha256"] for x in archives}) == 11
        assert "ontobase-python" not in names
        assert archive["package_exit"] == archive["unpacked_all_targets_exit"] == 0
        up = load(f"{upgrade}/old-candidate.json")
        assert up["exit_code"] == 0 and up["old_candidate_differences"] == {"read": 0, "restored": 0}
        assert up["release_artifacts"] == 4 and all(f"U{i}" in up for i in range(1, 7))
        for u7 in ["old-old", "old-candidate", "default-unsupported"]:
            assert "exit_code=0" in read(f"{upgrade}/u7/{u7}.txt")
        wheel = wheel_matrix(platform,up)
        report["platforms"][platform] = {"unpacked_archives": 11, "python_publish": False,
                                          **wheel, "upgrade_groups": 7}
    q5 = read("query/q5.log")
    assert "Q5 pairs=288 diff=0" in q5 and len(re.findall(r"^E=.*pairs=12 diff=0$", q5, re.M)) == 24
    assert "hidden_blank_privileged=1 hidden_or_unknown_public_controls=4 expired_history_and_point_controls=12" in q5
    q1 = read("reasoner/q1.log")
    for view in ("Global", "AuthorizedDomain"):
        assert f"Q1 view={view} checked=1536 mismatch=0" in q1
    report["q1_executions"] = 3072
    database = read("formats/2b9e748-database.log")
    assert "RDFLib 7.6.0 host_export=36/36 restored=36/36" in database
    assert database.count("host_graph_delta=0 reopened_graph_delta=0") == 36
    rejected = read("formats/2b9e748-rdf-audit.log")
    assert rejected.count("extra_facts=0 extra_receipts=0") == 55
    assert rejected.count(" positive=4 normal_multirow=ok") == 3
    report["rdf"] = {"independent_exports": 36, "reopened_imports": 36,
                     "contract_rejections": 52, "additional_forged_inferences": 3, "positive_cases": 12}
    mixed = read("storage/mixed-historical-proofs-windows.txt")
    assert "checked_projections=84 fork_and_restored_transcript_differences=0" in mixed
    report["mixed_history_projections"] = 84
    assert "point_and_history=34/34 privileged_positive=1/1 differences=0" in read("query/q2-consumer.log")
    assert read("query/q2-probe.log").rstrip().endswith("exit=0")
    algebra = read("query/public-contract.log")
    assert "public_rights=false public_unbound=[(0, 10)]" in algebra
    assert "public_rights=true public_unbound=[(0, 2), (5, 7), (8, 10)]" in algebra
    assert len(re.findall(r"^Q4 .*changed_WAL_bytes=0 service_connections=0$", algebra, re.M)) == 14
    report["q2_point_and_history"] = 34
    report["q4_positioned_rejections"] = 14
    report["q5_pairs"] = 288
    construct = read("query/construct-authority.log")
    for view in ("Global", "AuthorizedDomain"):
        assert len(re.findall(rf"^view={view} valid_at=.* low_A=0 low_B=0 staff_A=0 ", construct, re.M)) == 5
        assert f"view={view} exact_budget=12 one_below=11 authorized_answers=3" in construct
    assert construct.rstrip().endswith("exit=0")
    report["construct_scope_time_groups"] = 10
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O to enable evidence assertions")
    main()
