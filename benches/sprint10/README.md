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

For a calibration pass, export an independent directory with exactly 32 query
vectors or token sets, mask rows, and rows of exhaustive scores per corpus.
The export reads only the selected prefixes of these files. Original document
vectors are copied in full. The runner checks index and file sizes before
reading the calibration data.

```shell
python benches/sprint10/calibration_inputs.py --source target/s10 --output target/s10-cal
python benches/sprint10/run.py --base target/s10-cal --output results/s10-cal --only real-multi --calibrate
```

`--muvera R H P MIN_DOCS PER_MILLE MAX_DOCS` declares a calibration FDE geometry and
raw-document rerank curve. `--muvera-budget FDE_SCORES LINK_READS RAW_DOCS`
bounds the work of one request. Every query records the effective raw-document
limit, actual scorer counts, original bytes read, and observed shortlist.
The release run opens the product's default slot and obtains its request budget
from the slot. Its environment manifest records the persisted parameters, slot
digest and SHA-256 of every input file.

The frozen multi-vector slot uses 16 repetitions, four SimHash bits, 32
projected dimensions per bucket (8,192 total), 4-bit codes and seed 42. It
reranks up to `min(visible, clamp(ceil(0.17 × visible), 172, 1536))` originals.
The request-wide limits are 8,192 scores and 65,536 links. At wide visibility
the route scores centroids of microbuckets of at most 48 documents. The rerank
policy for MRL remains at 128 originals. [Calibration results](../../docs/validation/phase1/sprint10/retune/calibration/production-runs.md)

Use `--only synthetic-multi`,
`--only real-multi` or `--only real-256`/`real-512`/`real-768` for a single
corpus and slot. The complete run additionally evaluates both MRL byte ratios
and recall differences against the full-width control. Keep the encoding and
oracle processes off the measurement machine during timed runs. Finish Cargo
compilation, concurrent stress tests, and calibration diagnostics before
starting the final panel. Use a fresh output directory for each accepted
configuration. The full release panel performs 16 warmups per filter,
then measures all 128 held-out queries for five alternating A/B rounds.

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

Compare navigation with exhaustive scoring of each calibration corpus using:

```shell
python benches/sprint10/run.py --base target/s10-cal --output results/s10-ceilings --diagnose
```

The per-corpus diagnostics compare the actual graph shortlist, independently
scoring every visible 4-bit code, and exhaustive inner products of the original
unquantized query/document FDEs. All three select the same bounded number of
documents and use the same filtered MaxSim Top-10 as truth. Each TSV includes
the IDs lost or gained through navigation and both physical work counters.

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
