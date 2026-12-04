# Sprint 10 · calibration

| Corpus and slot | Visible | Raw doc cap | Recall@10 | Top-C coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| synthetic-multi · 0.5% | 100 | 100 | 1.00000 | 1.00000 | 1.305 | 1.358 | 1.041× |
| synthetic-multi · 1% | 200 | 172 | 1.00000 | 1.00000 | 2.243 | 2.210 | 0.985× |
| synthetic-multi · 5% | 1,000 | 172 | 1.00000 | 1.00000 | 3.500 | 10.760 | 3.074× |
| synthetic-multi · 25% | 5,000 | 850 | 1.00000 | 1.00000 | 14.287 | 50.845 | 3.559× |
| synthetic-multi · 100% | 20,000 | 1,536 | 0.98750 | 0.98750 | 33.313 | 202.323 | 6.073× |

| Corpus and slot | Mean documents reranked | Scored (mean / max) | Mean links | Mean raw bytes read (ANN / exhaustive) |
| --- | ---: | ---: | ---: | ---: |
| synthetic-multi · 0.5% | 100.0 | 100.0 / 100 | 0.0 | 1,629,440 / 1,629,440 |
| synthetic-multi · 1% | 172.0 | 200.0 / 200 | 0.0 | 2,805,376 / 3,258,320 |
| synthetic-multi · 5% | 172.0 | 1,000.0 / 1,000 | 0.0 | 2,795,568 / 16,235,728 |
| synthetic-multi · 25% | 850.0 | 5,000.0 / 5,000 | 0.0 | 13,809,840 / 81,085,968 |
| synthetic-multi · 100% | 1,536.0 | 8,192.0 / 8,192 | 8,252.5 | 24,968,544 / 324,364,800 |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| synthetic-multi | 82,240,000 | 324,364,800 | 6,336,896 | 417,340,672 | 996,089,856 |

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. The byte counts describe original vector payloads read by the timed query paths. Independent f64 and per-candidate verification runs outside those timers. Peak RSS covers the complete benchmark process, including index construction.
