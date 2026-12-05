# Sprint 10 · calibration

| Corpus and slot | Visible | Raw doc cap | Recall@10 | Top-C coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| synthetic-multi · 0.5% | 100 | 100 | 1.00000 | 1.00000 | 3.829 | 3.754 | 0.980× |
| synthetic-multi · 1% | 200 | 172 | 1.00000 | 1.00000 | 8.081 | 6.715 | 0.831× |
| synthetic-multi · 5% | 1,000 | 172 | 1.00000 | 1.00000 | 13.968 | 33.035 | 2.365× |
| synthetic-multi · 25% | 5,000 | 850 | 1.00000 | 1.00000 | 32.505 | 82.143 | 2.527× |
| synthetic-multi · 100% | 20,000 | 1,536 | 0.98438 | 0.98438 | 71.131 | 391.483 | 5.504× |

| Corpus and slot | Mean documents reranked | Scored (mean / max) | Mean links | Mean raw bytes read (ANN / exhaustive) |
| --- | ---: | ---: | ---: | ---: |
| synthetic-multi · 0.5% | 100.0 | 100.0 / 100 | 0.0 | 1,629,440 / 1,629,440 |
| synthetic-multi · 1% | 172.0 | 200.0 / 200 | 0.0 | 2,805,376 / 3,258,320 |
| synthetic-multi · 5% | 172.0 | 1,000.0 / 1,000 | 0.0 | 2,795,568 / 16,235,728 |
| synthetic-multi · 25% | 850.0 | 5,000.0 / 5,000 | 0.0 | 13,809,840 / 81,085,968 |
| synthetic-multi · 100% | 1,536.0 | 8,192.0 / 8,192 | 13,271.7 | 24,961,696 / 324,364,800 |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| synthetic-multi | 82,240,000 | 324,364,800 | 1,374,932 | 412,378,752 | 996,098,048 |

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. Peak RSS covers the complete benchmark process, including index construction.
