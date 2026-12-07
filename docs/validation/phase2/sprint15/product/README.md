# Sprint 15 · v0.3.0 local release review

The original local review and its four binaries use source commit `d2dd1a1b78e7f4c3e6aee876d8d70bf519b96309` and dependency-policy anchor `eca77b31858b80e72f190968f5de510be74b5d76`. The verification command checks those archived receipts, optionally hashes the original binaries, and verifies the subsequent security patch against its own lock and gate logs.

```console
python docs/validation/phase2/sprint15/product/verify.py --artifacts dist/v0.3
```

## serde_json security patch

PR #33's dependency audit reported RUSTSEC-2026-0649 and RUSTSEC-2026-0650 against `serde_json 1.0.154`. Commit `8289dfee070ba692111926e8c0a800c5bd8657b6` updates only that package's version and source checksum to 1.0.157. It is the new SBOM review anchor. The crate declares Rust 1.71 and MIT OR Apache-2.0. [CI #93 dependency log](https://github.com/MoSurge/OntoBase/actions/runs/47850545593/job/146737761151)

| Windows gate on the patched lock | Result |
| --- | --- |
| [Strict cargo-deny](security-patch/deny.log) | Exit 0 across advisories, bans, licenses and sources |
| [Locked Rust 1.90.0 workspace build](security-patch/msrv.log) | Exit 0 |
| [Locked workspace tests with Python removed from PATH](security-patch/test.log) | Exit 0, 359 passed, 0 failed, 17 ignored |

Each transcript records the LF SHA-256 of the lock tested before the lock-only commit. The source audit compares the committed trees against `d2dd1a1`. Both revisions have the same `crates/` tree, `cfda0a92e9e640d908ada491aed47160ae10b4f9`. The seven-suite and paired GGUF results below retain their original measurement revision. The four patched binaries are built and tested by the hosted Release dry-run. [Patch verification](security-patch/verified.json)

The regenerated SBOM covers 421 verified registry archives and 12 workspace members. The LF SHA-256 of `deny.toml` remains `772f4ebfc99292f918402dbf3998e02b961dab712ca26faa2a581fddda74fb94`. Regenerating the standard-library notices reproduced the same bytes. [Patched license reconciliation](../../../../../release/v0.3/license-check.json)

## Workspace and plugin compatibility

| Local Windows gate | Exit | Wall time |
| --- | ---: | ---: |
| [Formatting](gates/fmt.log) | 0 | 2.413 s |
| [Clippy, all workspace targets, warnings denied](gates/clippy.log) | 0 | 55.431 s |
| [Advisories, bans, licenses and sources](gates/deny.log) | 0 | 58.076 s |
| [Rust 1.90.0 workspace build](gates/msrv.log) | 0 | 19.546 s |
| [Workspace tests with Python removed from PATH](gates/test.log) | 0 | 692.770 s |

The default suite ran 359 passing tests across 61 harnesses, with 0 failures and 17 existing ignored cases. The source audit found 0 added production `unsafe`, `.unwrap()` or `.expect()` occurrences. All 421 registry tuples match the reviewed lock. The SBOM covers 421 registry packages and 12 workspace members. Its license reconciliation verified the source archives and 209 distinct bundled notice texts. [Source audit](gates/source-audit.json) · [Release notes and version check](gates/version.json) · [Original license reconciliation](https://github.com/MoSurge/OntoBase/blob/9ebc5961dc5f4fac6ca44dcdcfcc649c61cc4bf8/release/v0.3/license-check.json)

All 122 frozen methods retain their signatures and defaults, including the 110 shipped in v0.2. All 152 original public declarations in the inventory retain their reviewed shapes, including the six builder fields. Three required evidence readers and one explicit capability accessor were added. Existing v0.2 write and recovery paths keep the trusted-backend contract. The new RDF and authorized-domain paths use the negotiated evidence group. [Freeze comparison](gates/trait-freeze.json) · [Capabilities, partial backends and original consumer results](windows/traits/README.md) · [Migration](../../../../migration-v0.3.md)

## Windows release and upgrade

Rust 1.90.0 built the native Release CLI and full-engine `cp310-abi3` wheel. All five CPython minors from 3.11 through 3.15 passed the runtime, W3C, cancellation and PEP 561 checks. The five offline examples passed. Three clean installations from the candidate artifact directory took 17.490, 18.079 and 17.850 seconds. All 11 published-crate candidates compiled with all targets from their temporary unpacked archives. The Python binding retained `publish = false`. [Native artifacts](windows/platform/manifest.json) · [Package archive digests](windows/package/results.json) · [Platform log index](windows/README.md)

The old native producer created the test database. Its 16 direct observables and 14 observables from an imported bundle matched the candidate, including recovery after removing the source. The external v0.2 consumer used the original 12 files and passed 6 composition and 15 interchangeable-stack tests with both sets of libraries. [U1–U6](windows/upgrade/old-candidate.json) · [U7 old control](upgrade/windows/u7/old-old.log) · [U7 candidate](upgrade/windows/u7/old-candidate.log)

## Linux release

The Linux x86_64 lane ran inside the same digest-pinned `manylinux_2_28` image used by the release workflow, on a local Fedora CoreOS VM. Rust 1.90.0 built the Release CLI and full-engine wheel. Both ELF files required at most `GLIBC_2.28`. Five fresh consumer environments passed the typing and W3C checks across CPython 3.11–3.15. The five offline examples passed. The three cold Quickstarts completed in 3.656, 3.616 and 3.542 seconds. [Host and image provenance](linux/provenance.json) · [ELF CLI](linux/platform/readelf-0.txt) · [ELF extension](linux/platform/readelf-1.txt) · [Wheel audit](linux/platform/auditwheel.txt)

The four native files in the candidate inventory were hashed again after copying the Linux artifacts to the local distribution directory. Both wheels contain the bundled license notices. [Four SHA-256 digests](../../../../../release/v0.3/SHA256SUMS) · [Asset manifest](../../../../../release/v0.3/manifest.json)

Linux also passed 11/11 actual Cargo archives and all U1–U7 groups. Its old and new engines agreed on all 16 direct and 14 restored observables. [Cargo packages](linux/packages/results.json) · [U1–U6](linux/upgrade/old-candidate.json) · [U7 control](linux/upgrade/u7-old-old.log) · [U7 candidate](linux/upgrade/u7-old-candidate.log)

## Grounded QA

The raw and official-template protocols each evaluated 24 questions with the same three retrieval methods and the same snapshot, context and user message for each pair. Both used Qwen2.5-1.5B-Instruct Q4_K_M with seed 42, one inference thread, greedy decoding and a 96-token output limit. Scoring parsed the entire generated text as JSON. [Raw cases](benchmarks/qa/raw/cases.jsonl) · [Templated cases](benchmarks/qa/chat-template/cases.jsonl) · [Raw per-query timings](benchmarks/qa/raw/timings.jsonl) · [Templated per-query timings](benchmarks/qa/chat-template/timings.jsonl)

| Retrieval method | Evidence precision | Evidence recall | Supported coverage | Raw EM and F1 | Invalid raw | Templated EM and F1 | Invalid templated |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Vector | 26/72 | 26/32 | 16/22 | 7/24 | 12/24 | 0/24 | 24/24 |
| k-hop | 25/48 | 25/32 | 15/22 | 5/24 | 14/24 | 0/24 | 24/24 |
| PPR + PCST | 24/48 | 24/32 | 14/22 | 6/24 | 15/24 | 0/24 | 24/24 |

The raw run produced 41 format errors. All 72 official-template responses failed strict parsing, including 71 beginning with a Markdown fence. The official-template unsupported-answer proxy therefore has denominator zero and is undefined. Both groups exposed all 32 positive-control decoys in the separate privileged check and exposed zero in the tested contexts, prompts or generated responses. The largest full prompt used 969 UTF-8 bytes and 406 model tokens in raw mode, and 1,117 bytes and 435 tokens in template mode. The largest shared context was 699 bytes and 335 tokens. [Raw metrics and denominators](benchmarks/qa/raw/summary.json) · [Template metrics and denominators](benchmarks/qa/chat-template/summary.json)

## Release benchmark results

| Workload | Observations | Evidence |
| --- | --- | --- |
| Recursive deletions | 100 seeds × 1,000 edits, zero differences against full recomputation. Incremental update P50/P95/P99 was 46.6/141.1/906.0 µs. | [Reasoner](benchmarks/reasoner/summary.json) |
| Filtered ANN | 1,000,000 vectors × 1,024 dimensions, 16 queries at each of four selectivities, Recall@10 of 1.0 throughout. Scored/visible was 3.753% at 5% selectivity and 1.416% at 25%. | [ANN](benchmarks/ann/summary.json) |
| WAL recovery and cross-modal MVCC | Two process termination cuts, zero duplicate effects. Four writers performed 100,000 mutations with two readers. All 512,000 observable node states agreed, with zero ghost nodes. | [Recovery](benchmarks/recovery/summary.json) |
| Equal-budget grounded QA | 72 raw responses and 72 paired template responses with all strict-scoring outcomes above. | [QA](benchmarks/qa/summary.json) |
| Multimodal vectors | Five frozen slots. The minimum MUVERA recalls across five selectivities were 0.97891 on synthetic data and 0.97031 on SQuAD. At 5%/25%/100%, synthetic P95 speedups were 3.279×/3.455×/6.048×, and SQuAD speedups were 2.753×/6.059×/5.624×. All preregistered gates passed. | [Multimodal results](benchmarks/multimodal/summary.json) · [Gates](benchmarks/multimodal/gates.json) |
| Memory and telemetry | CHK-03 checked 30,906 points across 102 snapshots on each stack. The 120,000-event telemetry input yielded exactly four expected transitions, including restart runs. | [CHK-03](benchmarks/memory/chk03_release.log) · [100 Hz](benchmarks/memory/telemetry_100hz_release.log) |
| Lake and bundle recovery | The official Vortex 0.69.0 reader recovered 120,000 unique events. Iceberg Java 1.12.0 read three tables at three generations, both from the source and after bundle recovery. Each run completed 18 scans covering 40 rows with zero differences. The independent delivery reader performed 9 additional scans with zero source-file reads or secret entities. All 6 storage and 2 CLI bundle tests passed. | [Warm reader](benchmarks/archive/warm/official-reader.txt) · [Cold source](benchmarks/archive/cold/iceberg.log) · [Restored tables](benchmarks/archive/cold/restored-iceberg.log) · [Delivery](benchmarks/archive/cold/delivered-iceberg.log) · [Bundle tests](benchmarks/archive/summary.json) |

The single seven-suite Release process exited 0. Comparing the entire frozen Sprint 10 input directory before and after measurement covered 38 files and 5 directories, including the root. File contents, paths, lengths and recorded modification times all matched. The benchmarks used local release artifacts and the checksummed GGUF model. [Run transcript](benchmarks/run.log) · [Host and revision](benchmarks/environment.json) · [Seven-suite results](benchmarks/summary.json) · [Before](benchmarks/frozen-tree-before.json) · [After](benchmarks/frozen-tree-after.json) · [Combined review receipt](verified.json)
