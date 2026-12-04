"""Compare routing policies on the actual physical postings and 4-bit codes of a calibration OSEG."""

import argparse
import csv
import math
import os
from pathlib import Path
import struct

os.environ["OPENBLAS_NUM_THREADS"] = "1"
os.environ["OMP_NUM_THREADS"] = "1"
import numpy as np

p = argparse.ArgumentParser(description=__doc__)
p.add_argument("segment", type=Path)
p.add_argument("corpus", type=Path)
p.add_argument("output", type=Path)
p.add_argument("--candidate", type=int, required=True)
p.add_argument("--rust-ceilings", type=Path)
p.add_argument("--rust-scores", type=Path)
args = p.parse_args()
raw = np.memmap(args.segment, dtype="u1", mode="r")
assert bytes(raw[:4]) == b"OSEG"
headers = {}
for i in range(struct.unpack_from(">H", raw, 6)[0]):
    kind, ofs, length = struct.unpack_from(">I4xQQ", raw, 64 + 64 * i)
    headers[kind] = raw[ofs : ofs + length]
meta, records, codes, graph, _, _, param = [headers[x] for x in range(0x110, 0x117)]
assert len(meta) == 64 + 192 or len(meta) == 16 + 192
desc = meta[-192:]
dim, index, n, seed = struct.unpack_from(">IIIQ", desc, 12)
R, H, P = struct.unpack_from(">III", param, 0)
B = 1 << H
pad = 1 << (index - 1).bit_length()
assert dim == 128 and index == R * B * P and desc[10] == 4
mat = np.frombuffer(param, dtype=">f4", offset=64).astype("d")
planes = mat[: R * H * dim].reshape(R, H, dim)
jl = mat[R * H * dim :].reshape(R, P, dim)
qi = np.fromfile(args.corpus / "multi-query.idx", dtype="<u8").astype("i8")
assert (
    len(qi) == 33
    and (args.corpus / "multi-query.f32").stat().st_size == qi[-1] * dim * 4
)
assert (args.corpus / "multi-truth.f64").stat().st_size == 32 * n * 8
qt = np.fromfile(args.corpus / "multi-query.f32", dtype="<f4").reshape(-1, dim)
truth = np.memmap(args.corpus / "multi-truth.f64", dtype="<f8", mode="r", shape=(32, n))
oracle = np.argsort(-truth, axis=1, kind="stable")[:, :10]
mask = (1 << 64) - 1


def sign(i):
    x = (seed + i) & mask
    x = ((x ^ (x >> 30)) * 0xBF58476D1CE4E5B9) & mask
    x = ((x ^ (x >> 27)) * 0x94D049BB133111EB) & mask
    return 1 - 2 * ((x ^ (x >> 31)) & 1)


rotation = np.fromiter((sign(i) / math.sqrt(pad) for i in range(index)), dtype="d")
bits = 1 << np.arange(H)
q = np.zeros((32, pad), dtype="d")
for query in range(32):
    tokens = qt[qi[query] : qi[query + 1]].astype("d")
    for r in range(R):
        groups = ((tokens @ planes[r].T) > 0) @ bits
        sums = np.zeros((B, dim))
        np.add.at(sums, groups, tokens)
        q[query, r * B * P : (r + 1) * B * P] = (sums @ jl[r].T).astype("f").ravel()
q[:, :index] *= rotation
step = 1
while step < pad:
    x = q.reshape(32, -1, 2 * step)
    a = x[:, :, :step].copy()
    b = x[:, :, step:].copy()
    x[:, :, :step] = a + b
    x[:, :, step:] = a - b
    step *= 2
scales = np.max(np.abs(q), axis=1) / 32767
q = np.sign(q) * np.floor(np.abs(q / np.where(scales == 0, 1.0, scales)[:, None]) + 0.5)
factors = np.ndarray(
    (n,), dtype=">f8", buffer=records, offset=24, strides=(64,)
).astype("d")
packed = codes.reshape(n, 4, pad // 8)
scores = np.empty((32, n), dtype="d")
sketch = np.empty((n, 128), dtype="f")
axes = np.arange(128) * 2017 % (pad)
for start in range(0, n, 96):
    stop = min(n, start + 96)
    v = np.zeros((stop - start, pad), dtype="i1")
    for k in range(4):
        v += (
            np.unpackbits(packed[start:stop, k, :], axis=1, bitorder="little").astype(
                "i1"
            )
            << k
        )
    v = 2 * v - 15
    scores[:, start:stop] = (
        (q @ v.astype("d").T) * scales[:, None] * factors[None, start:stop]
    )
    sketch[start:stop] = v[:, axes] * factors[start:stop, None]
m = min(128, max(1, (n + 2047) // 2048))
k = min(32, max(1, (n + m * 96 - 1) // (m * 96)))
offset = n * 16 * 4 + 8 + (m + m * k) * 64
offsets = np.frombuffer(graph, dtype=">u4", count=m * k + 1, offset=offset)
post = np.frombuffer(
    graph, dtype=">u4", count=n, offset=offset + 4 * (m * k + 1)
).astype("i4")
assert np.array_equal(np.sort(post), np.arange(n))
groups = [
    post[offsets[i] : offsets[i + 1]]
    for i in range(m * k)
    if offsets[i] != offsets[i + 1]
]


# All splits depend only on document codes. Split a large cell on its
# farthest-pair bisector at its median; tie order is physical row ID.
def split(ids, maximum):
    if len(ids) <= maximum:
        return [ids]
    x = sketch[ids]

    def dist(center):
        return ((x - center) ** 2).sum(axis=1)

    a = x[np.argmax(dist(x[len(x) // 2]))]
    b = x[np.argmax(dist(a))]
    order = np.lexsort((ids, dist(a) - dist(b)))
    mid = len(ids) // 2
    return split(ids[order[:mid]], maximum) + split(ids[order[mid:]], maximum)


def choose(sc, groups, method, budget):
    quality = []
    seen = np.zeros(n, dtype=bool)
    count = 0
    for parts in groups:
        if method == "sample2":
            take = min(12, len(parts))
            selected = parts[np.arange(take) * len(parts) // take]
            seen[selected] = True
            count += take
            z = np.sort(sc[selected])
            quality.append(z[-2:].mean())
        else:
            # Inner product with a full-dimensional, precomputed mean of the
            # dequantized, factor-corrected codes is linear in the row scores.
            quality.append(sc[parts].mean())
            count += 1
    assert count < budget
    for g in np.argsort(-np.array(quality), kind="stable"):
        ids = groups[g]
        extra = ids[~seen[ids]][: budget - count]
        count += len(extra)
        seen[extra] = True
        if count == budget:
            break
    return np.flatnonzero(seen)


ids = np.arange(n)


def top(score, selected):
    return selected[np.lexsort((selected, -score[selected]))[: args.candidate]]


print(
    "segment",
    args.segment.name,
    "rows",
    n,
    "dimension",
    index,
    "cells",
    len(groups),
    "C",
    args.candidate,
    flush=True,
)
if args.rust_scores:
    native = np.memmap(args.rust_scores, dtype="<f8", mode="r", shape=(32, n))
    relative = np.max(np.abs(native - scores) / np.maximum(1.0, np.abs(native)))
    print("max_relative_error_against_native_quantized_scores", relative, flush=True)
    assert relative <= 1e-10
if args.rust_ceilings:
    with args.rust_ceilings.open() as f:
        native = {
            int(r["query"]): int(r["quantized_matches"])
            for r in csv.DictReader(f, delimiter="\t")
            if r["rate_pm"] == "1000" and int(r["cap"]) == args.candidate
        }
    assert len(native) == 32
    for i, sc in enumerate(scores):
        assert native[i] == len(set(oracle[i]).intersection(top(sc, ids)))
    print("native_quantized_TopC_coverage_matches", len(native), "/ 32", flush=True)
with args.output.open("w", newline="") as f:
    w = csv.writer(f, delimiter="\t", lineterminator="\n")
    w.writerow(
        [
            "partition",
            "routing",
            "budget_including_prototypes",
            "cells",
            "query",
            "scored_documents",
            "quantized_exhaustive_hits",
            "visited_oracle",
            "shortlist_hits",
        ]
    )
    for maximum in (0, 96, 48, 24):
        parts = (
            groups
            if maximum == 0
            else [g for cell in groups for g in split(cell, maximum)]
        )
        for method in ("mean", "sample2") if maximum == 0 else ("mean",):
            for budget in (7600, 8192):
                hits = 0
                visited = 0
                upperbound = 0
                for i, sc in enumerate(scores):
                    selected = choose(sc, parts, method, budget)
                    base = set(oracle[i])
                    possible = len(base.intersection(top(sc, ids)))
                    reached = len(base.intersection(selected))
                    final = len(base.intersection(top(sc, selected)))
                    w.writerow(
                        [
                            maximum,
                            method,
                            budget,
                            len(parts),
                            i,
                            len(selected),
                            possible,
                            reached,
                            final,
                        ]
                    )
                    upperbound += possible
                    hits += final
                    visited += reached
                print(
                    "split",
                    maximum,
                    "cells",
                    len(parts),
                    method,
                    "budget",
                    budget,
                    "quantized_full",
                    upperbound,
                    "visited",
                    visited,
                    "TopC",
                    hits,
                    flush=True,
                )
