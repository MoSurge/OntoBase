"""Compare exact registry package identities; distinguish upgrades from pure additions."""
import argparse
import json
from pathlib import Path
import tomllib

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("baseline", type=Path)
parser.add_argument("candidate", type=Path)
args = parser.parse_args()


def registry(path):
    packages = tomllib.loads(path.read_text(encoding="utf-8"))["package"]
    return {(row["name"], row["version"], row["source"]) for row in packages if "source" in row}


base, candidate = map(registry, (args.baseline, args.candidate))
print(json.dumps({
    "baseline_registry_packages": len(base),
    "candidate_registry_packages": len(candidate),
    "added": sorted(candidate - base),
    "removed": sorted(base - candidate),
}, indent=2))
