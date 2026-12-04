"""Rank the 32 calibration queries against all visible, unquantized production FDEs.

Input is a physically separate 32-query copy. No blind query is accepted.
This diagnostic measures the exact FDE candidate ceiling; it builds no graph.
"""

import argparse
import csv
import hashlib
import os
from pathlib import Path
from time import monotonic

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--corpus", type=Path, required=True)
parser.add_argument("--definition", type=Path, required=True)
parser.add_argument("--output", type=Path, required=True)
parser.add_argument("--threads", type=int, default=3)
args = parser.parse_args()
os.environ["OPENBLAS_NUM_THREADS"] = str(args.threads)
os.environ["OMP_NUM_THREADS"] = str(args.threads)
import numpy as np  # noqa: E402 -- OpenBLAS reads its thread count at import.

nq = 32
data = args.corpus
definition = args.definition.read_bytes()
params = np.frombuffer(definition, dtype=">u4", count=4, offset=28)
R, H, P = map(int, params[:3])
D = int.from_bytes(definition[12:16])
B = 1 << H
matrix = np.frombuffer(definition, dtype=">f4", offset=92).astype("d")
split = R * H * D
planes = matrix[:split].reshape(R * H, D)
projections = matrix[split:].reshape(R * P, D)
transform = np.ascontiguousarray(np.vstack([planes, projections]).T)
bits = np.left_shift(1, np.arange(H, dtype=np.int32))
buckets = np.arange(B, dtype=np.int32)
di = np.fromfile(data / "multi-doc.idx", dtype="<u8").astype("i8")
qi = np.fromfile(data / "multi-query.idx", dtype="<u8").astype("i8")
n = len(di) - 1
assert len(qi) == nq + 1
assert (data / "multi-query.f32").stat().st_size == int(qi[-1]) * D * 4
assert (data / "multi-truth.f64").stat().st_size == nq * n * 8
assert (data / "masks.u32").stat().st_size == nq * n * 4
documents = np.memmap(
    data / "multi-doc.f32", dtype="<f4", mode="r", shape=(int(di[-1]), D)
)
queries = np.fromfile(data / "multi-query.f32", dtype="<f4").reshape(-1, D)
truth = np.memmap(data / "multi-truth.f64", dtype="<f8", mode="r", shape=(nq, n))
masks = np.memmap(data / "masks.u32", dtype="<u4", mode="r", shape=(nq, n))


def aggregate(encoded, owner, count, repeat, doc):
    codes = (encoded[:, repeat * H : (repeat + 1) * H] > 0) @ bits
    projected = encoded[:, R * H + repeat * P : R * H + (repeat + 1) * P]
    keys = owner * B + codes
    order = np.argsort(keys, kind="stable")
    sorted_keys = keys[order]
    starts = np.flatnonzero(np.r_[True, sorted_keys[1:] != sorted_keys[:-1]])
    unique = sorted_keys[starts]
    values = np.zeros((count * B, P), dtype="d")
    values[unique] = np.add.reduceat(projected[order], starts, axis=0)
    if doc:
        values[unique] /= np.diff(np.r_[starts, len(order)])[:, None]
        # A Hamming-distance transform selects the nearest nonempty sign
        # bucket. The low-order index breaks ties by original token position.
        stride = len(owner) + 1
        nearest = np.full(count * B, (H + 1) * stride, dtype="i4")
        nearest[unique] = order[starts]
        missing = nearest >= stride
        nearest = nearest.reshape(count, B)
        for j in range(H):
            nearest = np.minimum(nearest, nearest[:, buckets ^ (1 << j)] + stride)
        values[missing] = projected[nearest.ravel()[missing] % stride]
    return values.reshape(count, B * P).astype("f")


started = monotonic()
qowner = np.repeat(np.arange(nq), np.diff(qi))
qenc = queries.astype("d") @ transform
qt = [aggregate(qenc, qowner, nq, r, False) for r in range(R)]
scores = np.zeros((nq, n), dtype="d")
for first in range(0, n, 256):
    end = min(n, first + 256)
    encoded = documents[di[first] : di[end]].astype("d") @ transform
    owner = np.repeat(np.arange(end - first), np.diff(di[first : end + 1]))
    for r in range(R):
        d = aggregate(encoded, owner, end - first, r, True)
        scores[:, first:end] += qt[r].astype("d") @ d.astype("d").T
    if first % 4096 == 0:
        print("documents", end, "seconds", round(monotonic() - started, 1), flush=True)

args.output.mkdir(parents=True, exist_ok=True)
stem = f"{data.name}-R{R}-h{H}-p{P}"
with (args.output / (stem + "-query-ranks.tsv")).open("w", newline="") as f:
    writer = csv.writer(f, delimiter="\t", lineterminator="\n")
    writer.writerow(["per_mille", "visible", "query", "coarse_ranks_of_exact_top10"])
    print(
        "corpus",
        data.name,
        "R",
        R,
        "h",
        H,
        "p",
        P,
        "definition_sha256",
        hashlib.sha256(definition).hexdigest(),
    )
    for permille in (5, 10, 50, 250, 1000):
        visible = n * permille // 1000
        ranks = []
        for q in range(nq):
            ids = masks[q, :visible]
            actual = np.lexsort((ids, -truth[q, ids]))[:10]
            coarse = np.lexsort((ids, -scores[q, ids]))
            inverse = np.empty(visible, dtype="i4")
            inverse[coarse] = np.arange(1, visible + 1)
            row = inverse[actual]
            ranks.extend(row)
            writer.writerow([permille, visible, q, ",".join(map(str, row))])
        ranks = np.sort(ranks)
        print(
            "visible",
            visible,
            "required_C_for_304_309_314_318",
            *(int(ranks[x - 1]) for x in (304, 309, 314, 318)),
            "hits_at_C128",
            int(np.count_nonzero(ranks <= 128)),
            flush=True,
        )
print("elapsed_seconds", round(monotonic() - started, 1), flush=True)
