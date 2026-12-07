# Sprint 15 · Seven Release benchmarks

Candidate `d2dd1a1b78e7f4c3e6aee876d8d70bf519b96309`, seed 42, 13th Gen Intel(R) Core(TM) i5-13500H on Windows x64. The seven suites completed with exit 0. The engine, frozen Sprint 10 vectors and GGUF weights stayed local. [Source fingerprint and hardware](environment.json) · [Unified log](run.log) · [Machine-readable suite results](summary.json)

## Query, storage and reasoning

- Every one of 100,000 recursive edits matched independent full recomputation. Release process time 27.24 s, peak working set 10,887,168 bytes. [Reasoning receipts](reasoner/summary.json)
- The dense ANN test covered 1,000,000 rows × 1024 dimensions. Four filtered Recall@10 values, ordered by selectivity, were 0.5% = 1.0000, 1.0% = 1.0000, 5.0% = 1.0000, 25.0% = 1.0000. [Per-query truth and results](ann/queries.jsonl)
- WAL restarts and replay covered 2 process cuts. Across 100,000 multimodal mutations and 512,000 snapshot/node checks there were 0 ghosts and 0 mismatches. [WAL and MVCC](recovery/summary.json)

## Frozen Sprint 10, memory and external readers

Sprint 10 checked 5 dataset/slot panels at five selectivities. All frozen limits passed. The 17 numerical input digests also match the Sprint 10 blind and Sprint 12 reference manifests. The name, length, timestamp and content SHA-256 of each of 38 input files matched before/after. [Complete retrieval, MRL and speedup table](multimodal/README.md) · [Gate verdict](multimodal/gates.json) · [Input fingerprints before](multimodal/inputs-before.json) · [After](multimodal/inputs-after.json)

The memory suite passed CHK-03 and the 100 Hz stream test. The archive suite passed the official Vortex 0.69.0 and Apache Iceberg 1.12.0 readers, plus 8 bundle tests. [Memory reports](memory/summary.json) · [Vortex](archive/warm/summary.json) · [Iceberg table snapshots](archive/cold/iceberg.log) · [Bundle counts](archive/summary.json)

The independent whole-tree inventory covered the root itself, all four subdirectories and all 38 files. Both serialized inventories had SHA-256 `03f2e95f3a38666b016fdaf816bdbf5e4fe084b17dfac9575e3f66f303211485`. [Before the vector workload](frozen-tree-before.json) · [After all seven suites](frozen-tree-after.json) · [Read-only verification](../frozen_sprint10.py) · [Host sample during SQuAD](performance-context.json)

## Equal-budget Grounded QA

One frozen Qwen2.5-1.5B-Instruct Q4_K_M GGUF and CPU backend ran each arm in a fresh process. Raw completion is the primary result. The second arm used exactly the same user text in the official embedded chat template. The strict scorer consumed every complete original response. [Preregistered weights and backend](../../preflight/qa/model.json) · [Raw scoring](qa/raw/summary.json) · [Chat scoring](qa/chat-template/summary.json)

| Arm | Method | Evidence P | Evidence R | Supported coverage | EM | F1 | Abstained | Invalid | Unsupported answers / answered |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| raw | vector | 26/72 | 26/32 | 16/22 | 7/24 | 7/24 | 0/24 | 12/24 | 12/12 |
| raw | k_hop | 25/48 | 25/32 | 15/22 | 5/24 | 5/24 | 0/24 | 14/24 | 9/10 |
| raw | ppr_pcst | 24/48 | 24/32 | 14/22 | 6/24 | 6/24 | 0/24 | 15/24 | 8/9 |
| chat-template | vector | 26/72 | 26/32 | 16/22 | 0/24 | 0/24 | 0/24 | 24/24 | 0/0 |
| chat-template | k_hop | 25/48 | 25/32 | 15/22 | 0/24 | 0/24 | 0/24 | 24/24 | 0/0 |
| chat-template | ppr_pcst | 24/48 | 24/32 | 14/22 | 0/24 | 0/24 | 0/24 | 24/24 | 0/0 |

- **raw** ran 72 prompts in 1042.575 s. Maximum context / full-prompt size was 699/969 UTF-8 bytes and 335/406 model tokens. The bait check returned 0/72 on retrieved evidence, 0/72 on complete prompts, 0/72 on all raw completions and 0/41 on malformed completions. [Cases](qa/raw/cases.jsonl) · [Per-call timings](qa/raw/timings.jsonl) · [Independent audit](qa/raw/audit.json)
- **chat-template** ran 72 prompts in 843.327 s. Maximum context / full-prompt size was 699/1117 UTF-8 bytes and 335/435 model tokens. The bait check returned 0/72 on retrieved evidence, 0/72 on complete prompts, 0/72 on all raw completions and 0/72 on malformed completions. [Cases](qa/chat-template/cases.jsonl) · [Per-call timings](qa/chat-template/timings.jsonl) · [Independent audit](qa/chat-template/audit.json)

Every case counts toward EM and F1. Evidence precision and recall use selected and required passages respectively. Supported coverage counts answerable questions. The unsupported-answer proxy measures imperfect exact answers or insufficient citations among valid non-abstaining answers. Both arms used the same 32/32 positive bait control and the same paired, authorized retrieval.

The raw arm includes retrieval in both stores and model initialization. The chat arm loaded a fresh model and consumed the same captured retrievals. In the chat arm 71 originals started with Markdown fences. The remaining original emitted a JSON number as an evidence ID. All 72 scored as invalid and the unsupported-answer proxy has a zero denominator. [Per-arm analysis and raw records](qa/README.md)
