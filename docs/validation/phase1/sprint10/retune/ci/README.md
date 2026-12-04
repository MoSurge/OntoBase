# Sprint 10 · ci release

| Corpus and slot | Visible | Raw doc cap | Recall@10 | Top-C coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| synthetic-ci-multi · 0.5% | 10 | 10 | 1.00000 | 1.00000 | 0.048 | 0.041 | 0.854× |
| synthetic-ci-multi · 1% | 20 | 20 | 1.00000 | 1.00000 | 0.085 | 0.181 | 2.129× |
| synthetic-ci-multi · 5% | 100 | 100 | 1.00000 | 1.00000 | 0.404 | 0.652 | 1.614× |
| synthetic-ci-multi · 25% | 500 | 172 | 1.00000 | 1.00000 | 2.257 | 2.472 | 1.095× |
| synthetic-ci-multi · 100% | 2,000 | 340 | 1.00000 | 1.00000 | 6.424 | 7.266 | 1.131× |

| Corpus and slot | Mean documents reranked | Scored (mean / max) | Mean links | Mean raw bytes read (ANN / exhaustive) |
| --- | ---: | ---: | ---: | ---: |
| synthetic-ci-multi · 0.5% | 10.0 | 10.0 / 10 | 0.0 | 40,336 / 40,336 |
| synthetic-ci-multi · 1% | 20.0 | 20.0 / 20 | 0.0 | 80,888 / 80,888 |
| synthetic-ci-multi · 5% | 100.0 | 100.0 / 100 | 0.0 | 402,800 / 402,800 |
| synthetic-ci-multi · 25% | 172.0 | 500.0 / 500 | 0.0 | 698,344 / 2,019,296 |
| synthetic-ci-multi · 100% | 340.0 | 2,000.0 / 2,000 | 0.0 | 1,376,856 / 8,074,752 |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| synthetic-ci-multi | 8,224,000 | 8,074,752 | 641,216 | 17,425,536 | 43,757,568 |

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. The byte counts describe original vector payloads read by the timed query paths. Independent f64 and per-candidate verification runs outside those timers. Peak RSS covers the complete benchmark process, including index construction.
