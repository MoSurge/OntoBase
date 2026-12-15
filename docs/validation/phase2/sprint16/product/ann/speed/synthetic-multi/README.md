# Sprint 10 · release

| Corpus and slot | Visible | Raw doc cap | Recall@10 | Top-C coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| synthetic-multi · 0.5% | 100 | 100 | 1.00000 | 1.00000 | 1.522 | 1.419 | 0.932× |
| synthetic-multi · 1% | 200 | 172 | 1.00000 | 1.00000 | 2.744 | 2.414 | 0.880× |
| synthetic-multi · 5% | 1,000 | 172 | 1.00000 | 1.00000 | 3.407 | 11.096 | 3.257× |
| synthetic-multi · 25% | 5,000 | 850 | 1.00000 | 1.00000 | 14.881 | 51.348 | 3.451× |
| synthetic-multi · 100% | 20,000 | 1,536 | 0.97891 | 0.97891 | 33.027 | 199.834 | 6.051× |

| Corpus and slot | Mean documents reranked | Scored (mean / max) | Mean links | Mean raw bytes read (ANN / exhaustive) |
| --- | ---: | ---: | ---: | ---: |
| synthetic-multi · 0.5% | 100.0 | 100.0 / 100 | 0.0 | 1,627,516 / 1,627,516 |
| synthetic-multi · 1% | 172.0 | 200.0 / 200 | 0.0 | 2,795,964 / 3,244,852 |
| synthetic-multi · 5% | 172.0 | 1,000.0 / 1,000 | 0.0 | 2,803,120 / 16,239,240 |
| synthetic-multi · 25% | 850.0 | 5,000.0 / 5,000 | 0.0 | 13,847,156 / 81,124,944 |
| synthetic-multi · 100% | 1,536.0 | 8,192.0 / 8,192 | 8,290.2 | 25,011,160 / 324,364,800 |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| synthetic-multi | 82,240,000 | 324,364,800 | 6,336,896 | 417,340,672 | 1,028,009,984 |

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. The byte counts describe original vector payloads read by the timed query paths. Independent f64 and per-candidate verification runs outside those timers. Peak RSS covers the complete benchmark process, including index construction.
