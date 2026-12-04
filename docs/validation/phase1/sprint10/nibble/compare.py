"""Compare this kernel's archived samples with 59c75ab, excluding only timings."""

import argparse
import csv
import gzip
import hashlib
import json
from pathlib import Path


HERE = Path(__file__).resolve().parent
PREVIOUS = HERE.parent / "retune"
RATES = (5, 10, 50, 250, 1000)


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def compare(folder, previous, label, calibration):
    for item in (folder, previous):
        summary = read(item / "summary.json")[label]
        with gzip.open(item / f"{label}.tsv.gz", "rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != summary["query_tsv_sha256"]:
                raise ValueError(f"{item}/{label}: TSV checksum mismatch")
    current, baseline = (read(d / "environment.json") for d in (folder, previous))
    for key in ("measured_slots", "input_manifest_sha256" if calibration else "input_sha256"):
        if current[key] != baseline[key]:
            raise ValueError(f"{label}: {key} changed")
    if current["muvera_override"] is not None or current["muvera_budget_override"] is not None:
        raise ValueError(f"{label}: benchmark overrides enabled")
    queries, rounds = (range(32), range(1)) if calibration else (range(32, 160), range(5))
    expected = {(q, r, s) for q in queries for r in rounds for s in RATES}
    with (
        gzip.open(folder / f"{label}.tsv.gz", "rt", encoding="utf-8", newline="") as after,
        gzip.open(previous / f"{label}.tsv.gz", "rt", encoding="utf-8", newline="") as before,
    ):
        actual, reference = (csv.DictReader(f, delimiter="\t") for f in (after, before))
        if actual.fieldnames != reference.fieldnames:
            raise ValueError(f"{label}: TSV schema changed")
        cols = [c for c in reference.fieldnames if c not in ("ann_us", "exact_us")]
        count = 0
        for a, b in zip(actual, reference, strict=True):
            key = tuple(int(a[c]) for c in ("q", "round", "rate_pm"))
            expected.remove(key)
            different = [c for c in cols if a[c] != b[c]]
            if different:
                raise ValueError(f"{label} at {key}: changed columns {different}")
            count += 1
        if expected:
            raise ValueError(f"{label}: {len(expected)} missing samples")
    print(f"{folder.relative_to(HERE).as_posix()} {label}: {count} identical samples "
          f"across {len(cols)} non-timing columns")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("panel", choices=("calibration", "blind"))
    args = parser.parse_args()
    if args.panel == "calibration":
        for name in ("synthetic", "real", "synthetic-repeat"):
            corpus = name.split("-")[0]
            compare(HERE / "calibration" / name,
                    PREVIOUS / "calibration" / f"06-micro-r16-h4-p32-quiet-{corpus}",
                    f"{corpus}-multi", True)
    else:
        for slot in ("synthetic-multi", "real-multi", "real-768", "real-256", "real-512"):
            compare(HERE / "blind", PREVIOUS / "blind", slot, False)
