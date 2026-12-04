"""Sprint 10 review: deterministic inputs and an independent scalar reference."""

import argparse
import hashlib
import json
import math
import struct
from fractions import Fraction
from functools import cache
from pathlib import Path


SQUAD = {
    "train": "3527663986b8295af4f7fcdff1ba1ff3f72d07d61a20f487cb238a6ef92fd955",
    "dev": "95aa6a52d5d6a735563366753ca50492a658031da74f301ac5238b03966972c9",
}


def key(*parts):
    return "|".join(map(str, ("s10", 42, *parts))).encode("ascii")


def priority(*parts):
    return hashlib.sha256(key(*parts)).digest()


def id_digest(ids):
    return hashlib.sha256("".join(i + "\n" for i in ids).encode("ascii")).hexdigest()


def squad_manifest(directory):
    documents = set()
    queries = {}
    for split, expected in SQUAD.items():
        data = (directory / f"{split}-v1.1.json").read_bytes()
        digest = hashlib.sha256(data).hexdigest()
        assert digest == expected, (split, digest)
        print(f"SQuAD1.1 {split} bytes={len(data)} sha256={digest}")
        for article in json.loads(data)["data"]:
            for p in article["paragraphs"]:
                doc = hashlib.sha256(p["context"].encode("utf-8")).hexdigest()
                documents.add(doc)
                if split == "dev":
                    for qa in p["qas"]:
                        assert qa["id"] not in queries
                        queries[qa["id"]] = doc
    selected = sorted(documents, key=lambda d: (priority("doc", d), d))[:10_000]
    assert len(selected) == 10_000
    selected_set = set(selected)
    qids = sorted((q for q, d in queries.items() if d in selected_set),
                  key=lambda q: (priority("query", q), q))
    assert len(qids) >= 160
    print(f"selected_docs={len(selected)} ids_sha256={id_digest(selected)}")
    print(f"calibration_queries=32 ids_sha256={id_digest(qids[:32])}")
    print(f"held_out_queries=128 ids_sha256={id_digest(qids[32:160])}")


def noise(dim, *parts):
    raw = hashlib.shake_256(key(*parts)).digest(dim * 2)
    return [int.from_bytes(raw[i:i+2], "little") / 32768 - 1 for i in range(0, len(raw), 2)]


@cache
def prototype(dim, family, topic):
    return noise(dim, "prototype", family, topic)


def vector_set(family, row, dim):
    meta = priority("geometry", family, row)
    count = 16 + meta[0] % 33 if family == "doc" else 8 + meta[0] % 9
    result = []
    for pos in range(count):
        topic = meta[1 if pos % 5 else 2] % 64
        facet = priority("facet", family, row, pos)[0] % 32
        parts = zip(prototype(dim, "topic", topic), prototype(dim, "facet", facet),
                    noise(dim, "residual", family, row, pos), strict=True)
        raw = [x + 0.65 * y + 0.25 * z for x, y, z in parts]
        norm = math.sqrt(math.fsum(x*x for x in raw))
        result.append([struct.unpack("<f", struct.pack("<f", x / norm))[0] for x in raw])
    return result


def maxsim(query, document):
    if not query or not document:
        raise ValueError("empty token set")
    return math.fsum(max(math.fsum(a*b for a, b in zip(q, d, strict=True))
                         for d in document) for q in query)


def exact_fraction(query, document):
    # Every f32 is an exact binary rational. This intentionally expensive
    # reference only runs on a tiny fixture to check the floating-point oracle.
    return sum(max(sum(Fraction(x) * Fraction(y) for x, y in zip(q, d, strict=True))
                   for d in document) for q in query)


def binary(a, b, bits):
    used = (1 << bits) - 1
    xor, union = ((a ^ b) & used).bit_count(), ((a | b) & used).bit_count()
    intersection = ((a & b) & used).bit_count()
    return xor, Fraction(intersection, union) if union else Fraction(1)


def verify_oracle():
    q = [(1.0, 0.0), (0.0, 1.0)]
    both, repeated = list(q), [q[0], q[0]]
    assert maxsim(q, both) == 2 and maxsim(q, repeated) == 1
    assert maxsim(repeated, q) == 2 and maxsim(q, [(-1.0, 0.0)]) == -1
    for left, right in (([], q), (q, []), ([], [])):
        try:
            maxsim(left, right)
        except ValueError:
            continue
        raise AssertionError("accepted an empty token set")
    ties = {8: repeated, 3: repeated, 20: both}
    assert sorted(ties, key=lambda i: (-maxsim(q, ties[i]), i)) == [20, 3, 8]
    assert binary(0, 0, 8) == (0, 1) and binary(3, 12, 8) == (4, 0)
    assert binary(1 << 65 | 5, 6, 65) == (2, Fraction(1, 3))
    docs = [vector_set("doc", i, 32) for i in range(80)]
    queries = [vector_set("query", i, 32) for i in range(8)]
    ref = exact_fraction(queries[0][:3], docs[0][:5])
    assert math.isclose(maxsim(queries[0][:3], docs[0][:5]), float(ref), abs_tol=1e-13,
                        rel_tol=0)
    h = hashlib.sha256()
    for qi, query in enumerate(queries):
        visible = sorted(range(len(docs)), key=lambda i: (priority("mask", qi, i), i))[:20]
        ranking = sorted(visible, key=lambda i: (-maxsim(query, docs[i]), i))
        h.update(bytes(ranking[:10]))
        # An exact copy of the query at a hidden ID is excluded before scoring.
        augmented = docs + [query]
        assert sorted(visible, key=lambda i: (-maxsim(query, augmented[i]), i))[:10] == ranking[:10]
    print("scalar MaxSim asymmetry, empty sets, negative scores, ties, repeated tokens and rational check: PASS")
    print("Hamming/Tanimoto disjoint/empty union and 65-bit padding masking: PASS")
    print(f"synthetic seed=42 docs=80 queries=8 dim=32 visible_per_query=20 top10_sha256={h.hexdigest()}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--squad-dir", type=Path)
    args = parser.parse_args()
    if args.squad_dir:
        squad_manifest(args.squad_dir)
    verify_oracle()
