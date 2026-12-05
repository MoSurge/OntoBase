"""Sprint 11 review fixtures. Run with Python 3.11+ and no third-party packages."""

from hashlib import sha256
import json
from struct import pack


def memory_fixture():
    second = 1_000_000_000
    starts = [i * second for i in range(101)]
    samples = sorted(t + offset for t in starts for offset in (-1, 0, 1))
    history_rows = {"A": 0, "B": 0}
    point_counts = {"A": 0, "B": 0, "empty": 0}
    digest = sha256()
    for size in range(102):
        intervals = [
            ("AB"[i % 2], start, starts[i + 1] if i + 1 < size else None)
            for i, start in enumerate(starts[:size])
        ]
        for value, _, _ in intervals:
            history_rows[value] += 1
        for t in samples:
            visible = [v for v, lo, hi in intervals if lo <= t and (hi is None or t < hi)]
            expected = "AB"[min(size - 1, t // second) % 2] if size and t >= 0 else "empty"
            assert visible == ([] if expected == "empty" else [expected])
            digest.update(f"{size},{t},{expected}\n".encode("ascii"))
            point_counts[expected] += 1
    assert len(samples) == 303 and sum(point_counts.values()) == 30_906
    assert history_rows == {"A": 2601, "B": 2550}
    return {
        "stated_commits": 101,
        "complete_close_reopen_cycles": 50,
        "pinned_snapshot_ordinals_including_empty": 102,
        "valid_times_per_snapshot": len(samples),
        "point_expectations": point_counts,
        "point_expectations_sha256": digest.hexdigest(),
        "history_interval_rows_across_all_snapshots": history_rows,
        "last_snapshot_intervals_A_B": [51, 50],
    }


def tenths(k):
    if 0 <= k < 4000 or 43_000 <= k < 51_000 or 103_000 <= k < 120_000:
        return 851 if k % 2 == 0 else 779
    if 4000 <= k < 7000 or 10_000 <= k < 21_000 or 60_000 <= k < 71_000:
        return 885
    if 30_000 <= k < 41_000 or 90_000 <= k < 101_000:
        return 745
    return 815


def stream_fixture():
    n, width, hold = 120_000, 3000, 6000
    sums, digest = [0], sha256()
    for k in range(n):
        value = tenths(k)
        sums.append(sums[-1] + value)
        digest.update(pack(">Qqh", k, k * 10_000_000, value))

    # Compute whole qualifying runs off-line using an integer prefix sum. The
    # reference uses neither a rolling buffer nor the bridge's checkpoint.
    def runs(enter):
        start = None
        for k in range(width - 1, n + 1):
            total = sums[k + 1] - sums[k + 1 - width] if k < n else None
            qualifies = total is not None and (total >= 850 * width if enter else total <= 780 * width)
            if qualifies and start is None:
                start = k
            elif not qualifies and start is not None:
                if k - 1 - start >= hold:
                    yield (start + hold, "enter" if enter else "recover")
                start = None

    truth = sorted([*runs(True), *runs(False)])
    assert truth == [(17499, "enter"), (37499, "recover"), (67499, "enter"), (97499, "recover")]
    return {
        "sample_count": n,
        "sample_rate_hz": 100,
        "unique_input_sha256_be_u64_seq_i64_ns_i16_tenths": digest.hexdigest(),
        "truth_event_ticks": truth,
        "greatest_allowed_stated_mutations_for_strict_gate": (n - 1) // 1000,
    }


if __name__ == "__main__":
    print(json.dumps({"scope": "fixture oracle only", "CHK-03": memory_fixture(),
                      "telemetry": stream_fixture()}, indent=2))
