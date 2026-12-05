"""Independent exhaustive truth over original float32 files, with float64 arithmetic."""

import argparse
import hashlib
import time
from pathlib import Path

import numpy as np


def load(directory, prefix, dims):
    indices = np.fromfile(directory / (prefix + ".idx"), dtype="<u8").astype(np.int64)
    values = np.memmap(directory / (prefix + ".f32"), mode="r", dtype="<f4").reshape(
        -1, dims
    )
    assert (
        indices[0] == 0 and indices[-1] == len(values) and np.all(np.diff(indices) > 0)
    )
    return indices, values


def exhaustive(path, prefix, dim):
    di, docs = load(path, prefix + "-doc", dim)
    qi, questions = load(path, prefix + "-query", dim)
    target = path / (prefix + "-truth.partial")
    truth = np.memmap(target, dtype="<f8", mode="w+", shape=(len(qi) - 1, len(di) - 1))
    t0 = time.monotonic()
    q = np.asarray(questions, dtype=np.float64)
    if prefix == "mrl":
        assert np.all(np.diff(di) == 1) and np.all(np.diff(qi) == 1)
        d = np.asarray(docs, dtype=np.float64)
        d /= np.linalg.norm(d, axis=1)[:, None]
        q /= np.linalg.norm(q, axis=1)[:, None]
        truth[:] = q @ d.T
    else:
        # Blocks contain complete documents. No qrels, ranking, mask, FDE or engine
        # scores enter the oracle. A negative token dot product remains eligible.
        for lo in range(0, len(di) - 1, 32):
            hi = min(lo + 32, len(di) - 1)
            d = np.asarray(docs[di[lo] : di[hi]], dtype=np.float64)
            starts = di[lo:hi] - di[lo]
            for j in range(0, len(qi) - 1, 32):
                end = min(j + 32, len(qi) - 1)
                products = q[qi[j] : qi[end]] @ d.T
                best = np.maximum.reduceat(products, starts, axis=1)
                truth[j:end, lo:hi] = np.add.reduceat(best, qi[j:end] - qi[j], axis=0)
        # Independently compare individual cells against coordinate-wise Python f64 sums.
        import math

        for a, b in [(0, 0), (15, 31), (len(qi) - 2, len(di) - 2)]:
            expected = math.fsum(
                max(
                    math.fsum(float(x) * float(y) for x, y in zip(u, v, strict=True))
                    for v in docs[di[b] : di[b + 1]]
                )
                for u in questions[qi[a] : qi[a + 1]]
            )
            assert math.isclose(truth[a, b], expected, rel_tol=1e-12, abs_tol=1e-12)
    assert np.isfinite(truth).all()
    truth.flush()
    del truth
    final = path / (prefix + "-truth.f64")
    target.replace(final)
    with final.open("rb") as f:
        sha = hashlib.file_digest(f, "sha256").hexdigest()
    print(
        f"{prefix} exact original scores docs={len(di) - 1} queries={len(qi) - 1} "
        f"dim={dim} sha256={sha} seconds={time.monotonic() - t0:.2f}",
        flush=True,
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("modality", choices=["multi", "mrl"])
    args = parser.parse_args()
    if args.modality == "multi":
        idx = np.fromfile(args.directory / "multi-doc.idx", dtype="<u8")
        dim, extra = divmod(
            (args.directory / "multi-doc.f32").stat().st_size, int(idx[-1]) * 4
        )
        assert dim in (32, 128) and extra == 0
    else:
        dim = 768
    exhaustive(args.directory, args.modality, dim)
