"""Compare the reviewed API shapes and method bodies with an immutable candidate."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
BASE = HERE.parent / "preflight/traits"


def items(path):
    return {row["path"]: row for row in json.loads(path.read_bytes())["items"]}


def methods(surface):
    return {f"{name}.{entry['name']}": (entry["signature"], entry["body"])
            for name, row in surface.items() if row["kind"] == "trait"
            for entry in row["details"]["methods"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    old = items(BASE / "inventory.json")
    with tempfile.TemporaryDirectory() as tmp:
        dest = Path(tmp)
        subprocess.run([sys.executable, BASE / "inventory.py", "--candidate", args.candidate,
                        "--output", dest], check=True)
        new = items(dest / "inventory.json")
        summary = json.loads((dest / "summary.json").read_bytes())
    changed = []
    for name, row in old.items():
        if name not in new or row["kind"] != new[name]["kind"]:
            changed.append(name)
            continue
        for key, value in row["details"].items():
            if key != "methods" and new[name]["details"].get(key) != value:
                changed.append(f"{name}.{key}")
    before, after = methods(old), methods(new)
    changed.extend(name for name, pair in before.items() if after.get(name) != pair)
    additions = sorted(after.keys() - before.keys())
    expected = {"ProtectedEvidenceV1." + m for m in ("lineage", "descriptors", "witnesses")}
    expected.add("StorageBackend.protected_evidence_v1")
    v02_count = sum(m["first_sampled"] != "candidate" for m in
                    json.loads((BASE / "inventory.json").read_bytes())["methods"])
    if (len(before) != 122 or v02_count != 110 or changed or set(additions) != expected
            or new.keys() - old.keys() != {"ProtectedEvidenceV1"}
            or summary["v02_method_body_changes"] or summary["trait_input_output_signature_changes_since_v02"]
            or any(after[name][1] is not None for name in expected if name.startswith("ProtectedEvidenceV1."))):
        raise ValueError({"changed": changed, "added": additions, "v0.2_methods": v02_count})
    report = {"candidate": summary["revisions"]["candidate"], "unchanged_original_methods": len(before),
              "unchanged_v02_methods": v02_count, "unchanged_public_shapes": len(old),
              "unchanged_builder_fields": len(new["runtime::OntoBaseBuilder"]["details"]["fields"]),
              "changed": changed, "added": additions}
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8", newline="\n")
    print(json.dumps(report))


if __name__ == "__main__":
    main()
