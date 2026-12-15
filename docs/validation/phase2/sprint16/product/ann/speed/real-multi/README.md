# Sprint 10 · release

| Corpus and slot | Visible | Raw doc cap | Recall@10 | Top-C coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| real-multi · 0.5% | 50 | 50 | 1.00000 | 1.00000 | 4.465 | 4.456 | 0.998× |
| real-multi · 1% | 100 | 100 | 1.00000 | 1.00000 | 9.933 | 10.821 | 1.089× |
| real-multi · 5% | 500 | 172 | 0.97656 | 0.97656 | 14.926 | 41.606 | 2.787× |
| real-multi · 25% | 2,500 | 425 | 0.97266 | 0.97266 | 35.847 | 193.416 | 5.396× |
| real-multi · 100% | 10,000 | 1,536 | 0.97031 | 0.97031 | 128.495 | 762.695 | 5.936× |

| Corpus and slot | Mean documents reranked | Scored (mean / max) | Mean links | Mean raw bytes read (ANN / exhaustive) |
| --- | ---: | ---: | ---: | ---: |
| real-multi · 0.5% | 50.0 | 50.0 / 50 | 0.0 | 3,130,640 / 3,130,640 |
| real-multi · 1% | 100.0 | 100.0 / 100 | 0.0 | 6,244,512 / 6,244,512 |
| real-multi · 5% | 172.0 | 500.0 / 500 | 0.0 | 10,380,804 / 31,300,860 |
| real-multi · 25% | 425.0 | 2,500.0 / 2,500 | 0.0 | 25,119,128 / 156,396,856 |
| real-multi · 100% | 1,536.0 | 8,192.0 / 8,192 | 9,130.3 | 90,795,908 / 625,266,688 |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| real-multi | 41,120,000 | 625,266,688 | 3,395,520 | 672,129,920 | 1,837,293,568 |

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. The byte counts describe original vector payloads read by the timed query paths. Independent f64 and per-candidate verification runs outside those timers. Peak RSS covers the complete benchmark process, including index construction.
