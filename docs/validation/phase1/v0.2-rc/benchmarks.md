# v0.2 RC benchmark evidence

## Release measurements

The seven workloads ran together on product commit `c6c8da9`, seed 42, with no uncommitted changes in the recorded source scope. The Windows x64 host used a Core i5-13500H, 34,071,240,704 bytes of RAM and Rust 1.100.1. The full command, including builds, took 2,390.611 seconds and exited 0. The Linux compatibility, Windows MSRV, wheel installation and Quickstart checks have separate denominators. [Original command and exit](../sprint12/implementation/benchmarks/release.txt) · [Host and source digest](../sprint12/implementation/benchmarks/panel/environment.json) · [All seven results](../sprint12/implementation/benchmarks/panel/summary.json)

| Suite | Release denominator and observation | Raw evidence |
| --- | --- | --- |
| `reasoner` | 100 trajectories × 1,000 edits in dense cyclic and cross-ownership graphs. Zero differences from recomputation. Apply P50/P95/P99 were 39.7/87.0/125.9 µs. | [Every edit](../sprint12/implementation/benchmarks/panel/reasoner/edits.csv.gz) · [Summary and RSS](../sprint12/implementation/benchmarks/panel/reasoner/summary.json) |
| `ann` | 1,000,000 vectors × 1,024 float dimensions, 4-bit codes, 16 queries at each of 0.5/1/5/25%. Recall@10 was 1.000 in all four bins. Scored/visible was 3.753% and 1.416% at 5% and 25%. | [64 queries](../sprint12/implementation/benchmarks/panel/ann/queries.jsonl) · [Costs and latencies](../sprint12/implementation/benchmarks/panel/ann/summary.json) |
| `recovery` | Two writer termination points, child exits 71 and 72, both tests passed. 50,000 inserts + 50,000 deletes, 2,000 writer snapshots, 512,000 checked node states, zero partial commits, duplicate effects, mismatches or ghosts. | [Crash log](../sprint12/implementation/benchmarks/panel/recovery/crash.log) · [MVCC observations](../sprint12/implementation/benchmarks/panel/recovery/snapshots.jsonl) · [Summary](../sprint12/implementation/benchmarks/panel/recovery/summary.json) |
| `qa` | 24 questions, 22 answerable, 32 hidden or expired baits with visible positive controls. In vector / k-hop / PPR+PCST order, evidence P was 26/72, 25/48, 24/48. Evidence R was 26/32, 25/32, 24/32. Support coverage was 16/22, 15/22, 14/22. All methods respected the 800 context / 1,152 prompt token limits and had zero leaks and zero twin differences. Generation EM/F1 remains unmeasured. | [Per-case retrieval](../sprint12/implementation/benchmarks/panel/qa/cases.jsonl) · [Sources, tokenizer and denominators](../sprint12/implementation/benchmarks/panel/qa/summary.json) |
| `multimodal` | 128 blind queries per filter and corpus, five selectivities. Minimum MUVERA Recall@10 was 0.97891 on synthetic and 0.97031 on SQuAD. At 5/25/100%, synthetic P95 speedups were 3.209/3.467/5.934× and SQuAD 2.738/5.402/5.838×. Minimum 256/512-dimensional MRL recalls were 0.98047/0.98984. Gate violations were empty. | [SQuAD rows](../sprint12/implementation/benchmarks/panel/multimodal/real-multi.tsv.gz) · [Synthetic rows](../sprint12/implementation/benchmarks/panel/multimodal/synthetic-multi.tsv.gz) · [All slots](../sprint12/implementation/benchmarks/panel/multimodal/summary.json) · [Gates](../sprint12/implementation/benchmarks/panel/multimodal/gates.json) |
| `memory` | Each backend checked 102 slices and 30,906 point reads with zero residual conclusions/proofs. Each of four 100 Hz runs (local/in-memory × continuous/restarted) processed 120,000 unique samples with four source commits and zero extra or missing flips. | [CHK-03](../sprint12/implementation/benchmarks/panel/memory/chk03_release.log) · [All telemetry runs](../sprint12/implementation/benchmarks/panel/memory/telemetry_100hz_release.log) |
| `archive` | Official Vortex 0.69.0 read 120,000 telemetry events with zero missing/duplicate events. Official Iceberg Java 1.12.0 read three tables × three generations with Puffin available and withheld, 18 plans, 40 observed rows, zero differences or decoys. The bundle panel passed six storage and two SDK tests. | [Official Vortex](../sprint12/implementation/benchmarks/panel/archive/warm/official-reader.txt) · [Official Iceberg](../sprint12/implementation/benchmarks/panel/archive/cold/iceberg.log) · [Bundle tests](../sprint12/implementation/benchmarks/panel/archive/summary.json) |

## RC review of measurement inputs

The v0.2.0 release records engine revision `888fc77778f2924d6c6a12d4c79cdacbca0d11b2` on the merged Sprint 12 baseline. It has the same full Git tree (`d338081c56adf163181422047f021ec4c45cc3fe`) as the original version commit `3bd2253` used for the comparisons below.

The RC review rehashed the historical data and compared the measured product with version commit `3bd2253` on the Sprint 12 branch. The performance measurements above retain their original dates and binaries.

- The digest over 310 tracked inputs, using the normalized names and contents in `benches/measure.py::source_digest`, reproduced `c9dd03a8518dfe2869342fda8fb10c70adcb093738b2b891bb5ab0d79badc4a2` at `c6c8da9`. At `3bd2253` it was `f2b951af95a4168dcff42601f764ef2117f6bde1d58f90af54411365dbd4bc7a`. The nine changed product files are the root lockfile and eight package/dependency metadata files for the version bump. All 421 registry package records (including checksums and dependencies) matched exactly. All files under `benches/` and all product source and tests retained their Git object IDs. [Digest algorithm](../../../../benches/measure.py)
- Across the two commits, 318 unchanged inputs cover the remaining files under `crates/`, `benches/` and `deny.toml`. SHA-256 over sorted repository-relative UTF-8 paths, each followed by NUL and its raw 20-byte Git blob ID, was `fce8576e70650a429a9e7b5ddd227e9d957567ca50ef6ea7614b78eff2662b9c`. The benchmark driver `benches/run.py` has blob ID `a191f283e37d822369da5afd2844157188df6241`. The external reader programs and launchers under `implementation/{warm,cold}` were first committed with the evidence at `fbc1891`. Their RC copies match that commit. The recorded product digest covers `crates/` and `benches/`, so it does not attest separately to the uncommitted external programs at the time of the historical run.
- All 55 files in the historical panel checksum list matched both their byte length and SHA-256. All 17 frozen real/synthetic masks, vector payloads, indexes and oracle inputs in the local dataset cache matched the panel's SHA-256, covering 1,055,184,688 bytes. The RC check did not retune parameters or run new blind queries. [Panel checksums](../sprint12/implementation/benchmarks/panel/files.json) · [Dataset and slot fingerprints](../sprint12/implementation/benchmarks/panel/multimodal/environment.json)

## Replay

Run from the repository root with a writable Cargo cache, the frozen Sprint 10 inputs, the official Vortex reader toolchain and the Iceberg Java reader dependencies. Pin the binaries and input digests before comparing latencies, and keep the host idle. Each command below writes a separate output directory. [Vector input preparation](../../../../benches/sprint10/README.md) · [Vortex setup](../sprint12/implementation/warm/README.md) · [Iceberg setup](../sprint12/implementation/cold/README.md)

```shell
python benches/run.py --suite all --profile release --seed 42 --vector-inputs target/phase1/sprint10 --output results/v0.2/all
python benches/run.py --suite reasoner --profile release --seed 42 --output results/v0.2/reasoner
python benches/run.py --suite ann --profile release --seed 42 --output results/v0.2/ann
python benches/run.py --suite recovery --profile release --seed 42 --output results/v0.2/recovery
python benches/run.py --suite qa --profile release --seed 42 --output results/v0.2/qa
python benches/run.py --suite multimodal --profile release --seed 42 --vector-inputs target/phase1/sprint10 --output results/v0.2/multimodal
python benches/run.py --suite memory --profile release --seed 42 --output results/v0.2/memory
python benches/run.py --suite archive --profile release --seed 42 --output results/v0.2/archive
```

For the optional QA generation panel, provide the local GGUF and configured llama.cpp runner following the [QA setup](../../../../benches/README.md), then run `python benches/run.py --suite qa --profile release --seed 42 --qa-model ./models/model.gguf --output results/v0.2/qa-model`.
