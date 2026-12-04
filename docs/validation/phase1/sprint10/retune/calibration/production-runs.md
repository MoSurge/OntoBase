# Production-slot calibration

All runs use the physically isolated query IDs 0–31. Each cell contains the number of matching MaxSim Top-10 IDs out of 320 and the optimized-exhaustive/ANN P95 ratio. Runs 01–04 explored geometry or routing during development. Run 06 measured the final settings serially with model encoding and compilation stopped.

| Run | Corpus | 0.5% | 1% | 5% | 25% | 100% |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| [01-r16-h4-p16-c176-110-1280-real](01-r16-h4-p16-c176-110-1280-real/README.md) | real-multi | 320/320 · 0.96× | 320/320 · 1.00× | 308/320 · 2.45× | 302/320 · 8.11× | 298/320 · 13.20× |
| [01-r16-h4-p16-c176-110-1280-synthetic](01-r16-h4-p16-c176-110-1280-synthetic/README.md) | synthetic-multi | 320/320 · 0.43× | 320/320 · 0.72× | 320/320 · 3.04× | 320/320 · 3.95× | 311/320 · 7.01× |
| [02-r16-h4-p32-c172-170-1536-real](02-r16-h4-p32-c172-170-1536-real/README.md) | real-multi | 320/320 · 0.81× | 320/320 · 1.08× | 316/320 · 2.43× | 312/320 · 4.15× | 299/320 · 5.28× |
| [02-r16-h4-p32-c172-170-1536-synthetic](02-r16-h4-p32-c172-170-1536-synthetic/README.md) | synthetic-multi | 320/320 · 0.98× | 320/320 · 0.83× | 320/320 · 2.37× | 320/320 · 2.53× | 315/320 · 5.50× |
| [03-r24-h3-p24-c168-180-2304-real](03-r24-h3-p24-c168-180-2304-real/README.md) | real-multi | 320/320 · 0.96× | 320/320 · 0.96× | 310/320 · 2.58× | 316/320 · 5.04× | 305/320 · 4.67× |
| [04-512d-router-r16-h4-p32-c172-170-1536-real](04-512d-router-r16-h4-p32-c172-170-1536-real/README.md) | real-multi | 320/320 · 1.00× | 320/320 · 0.90× | 316/320 · 2.45× | 312/320 · 8.63× | 285/320 · 5.36× |
| [06-micro-r16-h4-p32-quiet-real](06-micro-r16-h4-p32-quiet-real/README.md) | real-multi | 320/320 · 1.14× | 320/320 · 1.00× | 316/320 · 3.07× | 312/320 · 5.23× | 313/320 · 5.78× |
| [06-micro-r16-h4-p32-quiet-synthetic](06-micro-r16-h4-p32-quiet-synthetic/README.md) | synthetic-multi | 320/320 · 1.16× | 320/320 · 0.68× | 320/320 · 2.50× | 320/320 · 2.55× | 316/320 · 5.49× |

Runs 01 and 02 used the original graph navigation at wide visibility. Run 03 compared a lower-dimensional FDE. Run 04 changed the posting partition to 512 dimensions for a single-variable comparison with run 02. Run 05 compares coverage for the production microbucket navigator. Run 06 measures that navigator with 16 repetitions, four hash bits, 32 projected dimensions, 4-bit codes and seed 42.

The raw-document limit is the smaller of the visible population and `clamp(ceil(0.17 × visible), 172, 1536)`. Across the 5%, 25% and 100% filters, this selects at most 172, 425 and 1,536 original documents on SQuAD and 172, 850 and 1,536 on the synthetic corpus. Every request permits at most 8,192 scores and 65,536 link reads.

| Corpus and router | Actual navigation | Exhaustive 4-bit FDE | Exhaustive original FDE | Additional lost / gained | Score budget saturated |
| --- | ---: | ---: | ---: | ---: | ---: |
| [04-512d-router-real-ceilings](04-512d-router-real-ceilings/real-multi-candidate-ceilings.tsv) | 285/320 | 318/320 | 318/320 | 33 / 0 | 32/32 |
| [05-micro-r16-h4-p32-ceilings-real](05-micro-r16-h4-p32-ceilings-real/real-multi-candidate-ceilings.tsv) | 313/320 | 318/320 | 318/320 | 5 / 0 | 32/32 |
| [05-micro-r16-h4-p32-ceilings-synthetic](05-micro-r16-h4-p32-ceilings-synthetic/synthetic-multi-candidate-ceilings.tsv) | 316/320 | 320/320 | 320/320 | 4 / 0 | 32/32 |

The 100% table uses the same 1,536-document limit at every stage. Exhaustive FDE rankings are offline diagnostics. The linked TSVs record each missing/gained entity ID, both hard limits, actual scores and links, and the source MaxSim reference.
