# MUVERA candidate coverage on the 32-query calibration partition

The probe evaluated 48 geometries on 10,000 SQuAD documents and 29 geometries on 20,000 synthetic documents. Each geometry uses the same 32 queries, five visibility masks and independent exhaustive f64 MaxSim truth. The denominator is 320 per cell. The exported canonical slot definition supplies both the SimHash hyperplanes and JL coefficients. The real and synthetic R16/h4/p16 controls reproduced all ten previously recorded f32 FDE coverage counts at C=128. [Calibration inputs and checksums](../calibration-inputs.json) · [Original controls](../../release/calibration/README.md)

## Candidate width

Each table entry gives the smallest candidate count that contains at least 309 of the 320 true results in **exhaustive, unquantized FDE** order. The 5%, 25% and 100% SQuAD masks contain 500, 2,500 and 10,000 documents respectively. At the default test floor of 160 candidates the 50- and 100-document masks are exact. The synthetic masks at these three rates contain 1,000, 5,000 and 20,000 documents.

| R / h / p | FDE dimensions | SQuAD C, 5% / 25% / 100% | Synthetic C, 5% / 25% / 100% |
| --- | ---: | --- | --- |
| 16 / 4 / 16 | 4,096 | 175 / 378 / 809 | 21 / 66 / 235 |
| 24 / 3 / 24 | 4,608 | 136 / 298 / 656 | 21 / 69 / 255 |
| 12 / 3 / 64 | 6,144 | 151 / 260 / 692 | 20 / 68 / 264 |
| 24 / 4 / 16 | 6,144 | 173 / 299 / 754 | 20 / 64 / 179 |
| 16 / 4 / 32 | 8,192 | 140 / 301 / 624 | 21 / 62 / 207 |
| 20 / 5 / 16 | 10,240 | 195 / 280 / 715 | 19 / 62 / 196 |
| 24 / 5 / 12 | 9,216 | 174 / 297 / 477 | 20 / 66 / 189 |
| 32 / 4 / 32 | 16,384 | 154 / 208 / 440 | 18 / 55 / 152 |

For example, R24/h3/p24 with C clamped to 176–1,500 at 12% of visible rows gives SQuAD coverage counts of 320, 320, 312, 309 and 315. The corresponding synthetic counts are all 320. This arithmetic describes the representation. The OSEG trials separately measure the effect of navigation, quantization, exact rescoring and their cost. [Complete 385-cell table with both candidate policies](candidate-ceilings.tsv) · [All 12,320 query/filter/geometry rows](query-ranks.tsv.gz) · [Run logs](coverage-run.log)

## Routing at full visibility

The saved SQuAD OSEG with R16/h4/p32, a 512-coordinate routing sketch and C=1,536 has 67 populated posting cells. Exhaustive evaluation of the production 4-bit codes recovers 318 of the 320 true documents. The measured navigation path recovers 285. Of its omissions, 20 were in the first 32 **unquantized** FDE ranks. The per-query quantized candidate coverage from the independent reader agreed with the production Rust diagnostic on all 32 queries. Across all 320,000 query/document scores the maximum absolute difference divided by `max(1, abs(Rust score))` was `3.15e-16` when rounded up. [Production shortlist comparisons](navigation-gap.tsv) · [Native diagnostic](04-512d-router-real-ceilings/real-multi-candidate-ceilings.tsv) · [Score cross-check](routing-r16h4p32-512.log)

The simulation reads the actual posted row IDs, bit planes, rotation and per-row correction factors. The full-dimensional centroid is the mean of the corrected document codes in the cell. Linearity makes its query score equal to the mean of the member inner products. The simulation debits one score for each centroid or sampled document, then consumes the postings in cell-score order. It tests the first 7,600 and 8,192 scores including this routing overhead. The split variants use a deterministic document-only median split on a farthest-pair bisector in 128 corrected, rotated coordinates. They keep the existing posting cells as parents.

| Posting partition and ordering | Cells | Top-C coverage at budget 7,600 | Top-C coverage at budget 8,192 |
| --- | ---: | ---: | ---: |
| Existing cells, top two of up to 12 sampled members | 67 | 289 | 307 |
| Existing cells, full centroid | 67 | 301 | 312 |
| At most 96 rows per cell, full centroid | 163 | 306 | 312 |
| At most 48 rows per cell, full centroid | 278 | 309 | 315 |
| At most 24 rows per cell, full centroid | 513 | 312 | 314 |

The posting-only sample simulation spends the full available score budget on sampled and posted rows. The measured production navigation also reserves work for the graph walk. These differences matter when comparing the actual 285 with the simulated 307. This experiment measures recall on calibration queries. Production latency and held-out recall have separate acceptance runs. [Per-query routing results](routing-r16h4p32-512.tsv) · [Routing log](routing-r16h4p32-512.log)

## Reproduction

Run from the repository root with Rust 1.90.0 and Python with NumPy. The measurements used Python 3.13.2 and NumPy 2.2.6 on Windows x64, Intel Core i5-13500H, 16 logical CPUs. FDE sweeps used one to three BLAS threads and routing used one. Sweep elapsed times include concurrent calibration jobs. [Machine and toolchain](01-r16-h4-p16-c176-110-1280-real/environment.json)

```shell
python benches/sprint10/calibration_inputs.py --source target/s10 --output target/s10-cal
cargo +1.90.0 run --locked --release -p ontobase-segment --example sprint10_muvera_definition -- 24 3 24 target/s10-cal/geometry.bin
python docs/validation/phase1/sprint10/retune/calibration/fde_coverage.py --corpus target/s10-cal/real --definition target/s10-cal/geometry.bin --output target/s10-cal/results
```

The first command copies only the 32 calibration queries from previously prepared inputs. The FDE probe checks file lengths before reading query vectors, oracle scores and masks. Substitute a geometry and corpus from the complete table to repeat a row. Each output contains the exact rank of every true Top-10 item, which determines the coverage at any C. Stable ties use the row ID. The FDE probe sums token vectors per query bucket and averages each populated document bucket. Empty document buckets use the earliest token at minimum SimHash Hamming distance. It accumulates in f64 and rounds bucket projections to f32 before ranking.

For the routing diagnostic, save the original calibration build's segment with the benchmark's `ONTOBASE_S10_DUMP_OSEG` option. The 512-dimensional posting fixture measured here is 669,421,888 bytes. Its OSEG header directory digest is `6451941f3d356bdbc502351f23dbd9e279593ea67cc898bcfebcc6678c38d31f`.

```shell
python docs/validation/phase1/sprint10/retune/calibration/routing_probe.py target/s10-cal/real/r16h4p32-512.oseg target/s10-cal/real target/s10-cal/routing.tsv --candidate 1536 --rust-ceilings docs/validation/phase1/sprint10/retune/calibration/04-512d-router-real-ceilings/real-multi-candidate-ceilings.tsv
```
