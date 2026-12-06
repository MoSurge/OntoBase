# Reproduce the v0.1 benchmarks

Run from the checkout with Python 3.11+ (standard library) and Rust 1.90 or
newer on PATH. Cargo builds the relevant optimized test executables with the
workspace lockfile. The first build needs access to the registry or an already
populated Cargo cache. Reuse a writable Cargo target directory between runs.

```shell
python benches/run.py --suite all --profile release --seed 42 --output results/v0.1
python benches/run.py --suite all --profile ci --seed 42 --output results/ci
```

Use a separate output directory per run. `--suite` also accepts `reasoner`,
`ann`, `recovery` and `qa`. Both profiles build optimized Rust. The CI
profile reduces the workload sizes. CPU scheduling, write order and latency
vary between runs. Keep the machine idle when comparing timings.

| Suite | Release | CI |
| --- | --- | --- |
| Cyclic reasoning | 100 trajectories × 1,000 verified edits | 4 × 64 |
| Filtered ANN | 4 × 250,000 vectors, 1,024 dimensions, 16 queries per filter | 10,000 vectors, 128 dimensions, 4 queries per filter |
| WAL and cross-modal MVCC | Two process-exit boundaries, 100,000 concurrent mutations | Both boundaries, 10,000 mutations |
| Grounded QA | Three retrieval methods on the published temporal fixture | Three methods using the CI fixture selection |

The reasoning oracle enumerates every simple proof rooted in surviving explicit
evidence after each edit, at two instants for three roles. It compares exact
scores, proof counts, permissions and visible leaves. The gzip CSV contains
the trajectory seed, step, mutated slot, generated payload, apply latency and
verified proof count. `new_q_eighths = -1` denotes a retraction. Latency
percentiles time incremental application only; process wall time includes the
independent oracle. RSS measures the benchmark process, excluding the compiler.

ANN uses a seeded mixture of 64 rank-six subspaces, four-bit Extended RaBitQ
and exact f32 ground truth. Archive records include the ten expected and
retrieved ordinals and score counts per query and independent filter. The
release gates use aggregate Recall@10 at each selectivity and require
`scored / visible < 0.15` at 5% and 25%. Compilation, corpus generation,
navigation construction and the oracle are excluded from ANN search latency.

The recovery suite starts a fresh writer process per fault point and verifies
the recovered durable receipt, effect and branch head before and after retry.
The concurrent workload checks every published write snapshot against its
independent reference under alternating authorization scopes. The seed rotates
writer slots in each disjoint lane; the operating system determines commit
order. These process failures exercise local WAL recovery.

`environment.json` identifies the toolchain, hardware, seed and source digest.
`summary.json` records the run status; each suite retains its inputs, raw logs
or case files and metrics under its own directory. A missing case, failed
subprocess or failed threshold returns a nonzero process status. See the
[published v0.1 run](../docs/validation/sprint8/week16/) for the archived
measurements.
## Phase 1 workloads

`--suite all` runs the original four suites and the multimodal, memory and archive suites. Use `--suite v0.1` to reproduce the original four together. Provide the frozen Sprint 10 corpus and exact truth with `--vector-inputs`. The CI profile selects the 2,000-document synthetic panel. [Input preparation and model hashes](sprint10/README.md)

```shell
python benches/run.py --suite all --profile release --seed 42 --vector-inputs target/s10 --output results/v0.2
python benches/run.py --suite archive --profile ci --seed 42 --output results/v0.2-archive-ci
```

The archive suite checks the official Vortex reader and Apache Iceberg Java reader in separate processes. Prepare JDK 21 and the pinned reader jars before starting an offline run. Each workload retains its native exit status and a log under its output directory. [Iceberg reader setup](../docs/validation/phase1/sprint12/fixture-review/table-reader) · [Vortex reader](../docs/validation/phase1/sprint12/implementation/warm/README.md)

## v0.3 raw and chat-template comparison

Install the pinned Qwen GGUF and CPU backend in an isolated benchmark environment. Use a separate Cargo target directory and fresh results directory. The Sprint 10 corpus and truth files are read-only inputs. The runner saves before/after fingerprints of the four corpus directories and places intermediate measurements under the requested output. [Model, backend and checksums](../docs/validation/phase2/sprint15/preflight/qa/model.json)

```shell
python benches/run.py --suite all --profile release --seed 42 --vector-inputs target/phase1/sprint10 --qa-model MODEL.gguf --qa-chat-template --output results/v0.3
```

`qa/raw/` contains the unchanged raw-completion benchmark. A fresh model process uses the frozen GGUF chat template in `qa/chat-template/`, passing each identical full prompt as one user message. Each arm keeps all 72 raw strings and strict scores in `cases.jsonl`, generation timings in `timings.jsonl`, and separate metrics in `summary.json`. The context and full submitted prompt must fit 800 and 1,152 tokens under both the reference UTF-8 byte counter and the model tokenizer, including the chat framing. Malformed completions stay in the denominator. Each arm audits retrieved, submitted and generated text against the hidden and expired baits. [Evaluation protocol](../docs/adr/ADR-023-Trait-Stability-and-v030-Release.md)
