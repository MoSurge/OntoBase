# B4-b · Host-authorized immutable lake probes

[Raw samples](samples.json) · [nearest-rank quantiles](summary.json) · [lease controls](safety.log) · [compile-time negative](deserialize.log)

Windows x64, Rust 1.90.0 release, seed 42, local warm filesystem. Concurrent
builds were active. These are end-to-end observations on a shared host.
The three arms rotate on the same IDs, with hit/miss order alternating.
Each cell has 20 warm-ups and 120 observations. All times below are µs.
Pairs are P50 / P95. Timing uses the Stage 1 B4-b fact_id fixture and
includes the authorized Parquet check whenever the hint says “maybe”.

## Query latency

| Archive | Case | Full scan | Existing lake_might_match | Pinned total | Pinned probe alone |
|---|---|---:|---:|---:|---:|
| E1 | miss | 171.2 / 353.4 | 3,051.8 / 8,714.3 | 81.7 / 130.5 | 81.6 / 130.4 |
| E1 | hit | 130.9 / 376.5 | 3,540.8 / 12,130.3 | 230.0 / 495.3 | 81.8 / 135.7 |
| E2 | miss | 199.0 / 346.7 | 6,054.2 / 12,764.9 | 93.1 / 140.6 | 93.0 / 134.0 |
| E2 | hit | 172.1 / 310.5 | 5,993.1 / 11,365.0 | 273.8 / 444.3 | 95.4 / 136.2 |
| E3 | miss | 166.2 / 469.9 | 7,796.8 / 20,299.3 | 60.7 / 136.8 | 60.4 / 100.4 |
| E3 | hit | 146.4 / 401.2 | 7,909.1 / 19,949.2 | 197.1 / 500.7 | 62.6 / 114.6 |
| E4_scaled | miss | 375.1 / 1,060.5 | 12,794.9 / 25,155.2 | 113.5 / 165.0 | 113.5 / 164.8 |
| E4_scaled | hit | 341.0 / 573.0 | 13,643.5 / 24,582.9 | 430.3 / 738.1 | 108.4 / 158.4 |

A pinned hit still needs a scan. The old storage helper assumes a scoped
receipt. The new host path additionally checks live permission, policy
generation and expiry around every probe. Slots reserve the entire requested
portable-byte allowance plus 1 KiB per permitted file and fixed overhead.
The counter is shared across clones of the issuing instance. It is a cap on
reservations, not a process RSS measurement.

## Cost to acquire and reuse

The first successful acquisition is one sample. Each subsequent batch takes
a fresh lease and runs 1, 10 or 100 absent probes with exact fallback,
dividing total elapsed time by that count. Each pair covers ten batches.
The handles in this workload expire after 60 s. Each allocation requests
16 MiB, 1,024 files and 64 KiB chunks.

| Archive | Rows | First pin | 1 | 10 | 100 | False positives | Detached negatives |
|---|---:|---:|---:|---:|---:|---:|---:|
| E1 | 1 | 7,887.1 | 14,171.3 / 28,494.2 | 1,456.3 / 3,149.3 | 189.9 / 400.0 | 0/120 | 100/100 |
| E2 | 3 | 9,769.5 | 20,314.9 / 24,578.6 | 1,920.4 / 4,917.6 | 189.2 / 396.9 | 3/120 | 99/100 |
| E3 | 2 | 15,360.4 | 31,866.3 / 39,512.2 | 2,672.0 / 3,520.8 | 325.3 / 656.2 | 3/120 | 99/100 |
| E4_scaled | 2050 | 34,310.4 | 39,544.4 / 45,391.1 | 3,640.0 / 5,028.8 | 345.7 / 529.8 | 0/120 | 100/100 |

The pinned and original hints agree on 960/960 requests. Both have zero
false negatives on 480 positives. To check independence from disk paths,
the harness moves each complete archive away, replays 100 measured absent
queries and requires identical answers. The old verifier must fail on
the detached path. All 400 answers matched. In the separate lease test
modifying a necessary file prevents a new acquisition, while the original
immutable lease still serves its exact authenticated snapshot.

The byte ledger is logical input volume computed from inventory and file
lengths, excluding host catalog I/O and in-memory digest reads. For E4,
each existing probe visits 794,128 portable bytes and 63,557 native
sidecar bytes. After acquisition each pinned probe reads zero bytes
from those paths. The immutable Puffin bytes are still hashed in memory.
Positive probes read 162,373 additional bytes from the standard Parquet
projection. This ledger does not measure OS cache misses.

## Reproduction

From the checkout, use Python 3.11+, an offline Cargo cache and the
read-only Stage 1 archive at its original location or pass `--source`
pointing to its `b/src` directory. The driver checks the two original Rust
file digests and substitutes a real host lease for the simulation. New
measurements are written below `target/s16-lake/results/`. The verify
command reads the archived receipts in this directory.

```powershell
$env:CARGO_TARGET_DIR = "$PWD\target\s16-build"
cargo +1.90.0 test --release --locked --offline -p ontobase-runtime --test pinned_lake -- --nocapture
cargo +1.90.0 test --locked --offline -p ontobase-runtime --doc PinnedLakeArchive
python -B docs/validation/phase2/sprint16/product/lake/bench.py
python -B docs/validation/phase2/sprint16/product/lake/bench.py --verify
```
