# Candidate-stage calibration

Thirty-two frozen calibration queries at each filter. Each fraction counts original MaxSim Top-10 IDs among at most 128 candidates. The exhaustive FDE columns rank every visible document with the specified FDE score. The denominator is 320 in each cell.

| Corpus | Visible | Production navigation | Exhaustive 4-bit FDE | Exhaustive original f32 FDE |
| --- | ---: | ---: | ---: | ---: |
| synthetic | 0.5% | 320/320 | 320/320 | 320/320 |
| synthetic | 1% | 320/320 | 320/320 | 320/320 |
| synthetic | 5% | 320/320 | 320/320 | 320/320 |
| synthetic | 25% | 320/320 | 320/320 | 320/320 |
| synthetic | 100% | 279/320 | 281/320 | 282/320 |
| real | 0.5% | 320/320 | 320/320 | 320/320 |
| real | 1% | 320/320 | 320/320 | 320/320 |
| real | 5% | 295/320 | 295/320 | 293/320 |
| real | 25% | 283/320 | 283/320 | 280/320 |
| real | 100% | 252/320 | 265/320 | 265/320 |

[Synthetic queries](synthetic-candidate-ceilings.tsv) · [SQuAD queries](real-candidate-ceilings.tsv) · [Alternative projection on synthetic calibration](../muvera-projection-calibration.txt)

The frozen representation uses 16 repetitions, four SimHash bits, 16 projected dimensions per bucket, and seed 42. The blind release panel uses the original production parameters. Calibration timings overlapped source encoding.
