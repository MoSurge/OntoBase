# Sprint 10 filtered vector retrieval

The official checkpoints supply CPU float32 ONNX graphs. Model preparation runs
outside Cargo, in an isolated Python 3.11+ environment. Allocate space for the
two models, source data, encoded vectors, and the independent exact scores.
The runner expects a Rust release build and the same 4-bit index and candidate
budget for all comparisons. [Frozen benchmark contract](../../docs/validation/phase1/sprint10/preflight/benchmark-contract.md)

```shell
python -m pip install numpy==2.2.6 onnxruntime==1.24.1 tokenizers==0.21.4
python benches/sprint10/inputs.py --base target/s10 --model synthetic
python benches/sprint10/inputs.py --base target/s10 --model colbert
python benches/sprint10/inputs.py --base target/s10 --model nomic
python benches/sprint10/oracle.py target/s10/synthetic multi
python benches/sprint10/oracle.py target/s10/real multi
python benches/sprint10/oracle.py target/s10/real mrl
python benches/sprint10/run.py --base target/s10 --output results/sprint10
```

The input step verifies the pinned SQuAD archive and model digests and records
tokenizer and embedding digests. ColBERT queries retain 32 positions with mask
augmentation. Its attention mask follows the checkpoint's
`attend_to_mask_tokens=false`. Document punctuation is removed after contextual
encoding. Nomic pools visible tokens, applies full-width layer normalization
and L2 normalization. Length bucketing restores the frozen entity order before
writing. Outputs contain little-endian float32 vectors, u64 token offsets and
u32 mask orderings. Ground truth reads only those originals.

For a calibration pass, append `--calibrate`. Use `--only synthetic-multi`,
`--only real-multi` or `--only real-256`/`real-512`/`real-768` for a single
corpus and slot. The complete run additionally evaluates both MRL byte ratios
and recall differences against the full-width control. Keep the encoding and
oracle processes off the measurement machine during timed runs.

The offline CI panel uses 2,000 documents, 32-dimensional tokens, and 16 test
queries. It exercises the same encoder, OSEG reader and independent oracle.

```shell
python benches/sprint10/inputs.py --base target/s10 --model synthetic --profile ci
python benches/sprint10/oracle.py target/s10/synthetic-ci multi
python benches/sprint10/run.py --base target/s10 --output results/sprint10-ci --profile ci
```

The Rust harness builds an OSEG with the production codec and queries the
release slot reader. Every entity has a visible, live Stated witness. Each
paired timed path builds the declared business filter, prepares its query, reads
the same OSEG raw values, and selects its final Top-10. Each slot is measured
on its own. The separate runtime tests cover restricted callers, hidden twins,
L0 replacement, restart and multiple-model composition.

The result directory contains the environment, test output, process peak RSS,
per-query TSV (gzip), metrics and a machine-readable gate verdict. Declared
threshold violations cause a nonzero exit on the blind acceptance panel.

To isolate the candidate ceiling, set `ONTOBASE_S10_DATA` to the full
`synthetic` or `real` input directory, `ONTOBASE_S10_MODEL=multi` and
`ONTOBASE_S10_DIAGNOSE=1`, then run:

```shell
cargo test --release --locked -p ontobase-segment --test sprint10_retrieval -- --ignored --nocapture
```

The diagnostic evaluates the first 32 calibration queries. The resulting
`candidate-ceilings.tsv` compares the actual graph shortlist, independently
scoring every visible 4-bit code, and exhaustive inner products of the original
unquantized 4,096d query/document FDEs. All three select at most 128 documents
and use the same filtered MaxSim Top-10 as truth.

### Coordinate-ordered f64 reference

The dependency-free Rust reference recomputes each dot product in ascending
coordinate order and sums query token maxima in their original order. Its
vector lanes hold distinct query tokens. For MRL it uses ordered f64 dot
products and norms of the complete 768d original. It compares every score
against the Python oracle and checks exact Top-10 IDs and ordering for all
five masks, for every calibration and blind query.

```shell
rustc --edition 2024 -O -C target-cpu=native benches/sprint10/ordered_oracle.rs -o target/ordered-oracle
target/ordered-oracle target/s10/synthetic multi 8
target/ordered-oracle target/s10/real multi 8
target/ordered-oracle target/s10/real mrl 8
```

On Windows use `target/ordered-oracle.exe` as the executable path. Pass
`target/s10/synthetic-ci multi 1` to check the smaller panel. An optional
final file path writes the ordered f64 matrix in query-major little-endian
layout and a sibling `.tsv` with both ordered ID lists, scores and the largest
absolute error in each visible group. Both destinations must be new files.
To compile with the pinned MSRV, archive all 2,400 comparisons and record
SHA-256 hashes of the original inputs and complete reference matrices, run

```shell
python benches/sprint10/check_ordered.py --base target/s10 --output results/sprint10/ordered --threads 8
```
