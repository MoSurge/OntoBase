# Sprint 10 · calibration

| Corpus and slot | Visible | Raw doc cap | Recall@10 | Top-C coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| real-multi · 0.5% | 50 | 50 | 1.00000 | 1.00000 | 4.388 | 4.386 | 1.000× |
| real-multi · 1% | 100 | 100 | 1.00000 | 1.00000 | 10.054 | 9.095 | 0.905× |
| real-multi · 5% | 500 | 172 | 0.98750 | 0.98750 | 15.914 | 38.994 | 2.450× |
| real-multi · 25% | 2,500 | 425 | 0.97500 | 0.97500 | 46.029 | 397.340 | 8.632× |
| real-multi · 100% | 10,000 | 1,536 | 0.89062 | 0.89062 | 142.019 | 761.882 | 5.365× |

| Corpus and slot | Mean documents reranked | Scored (mean / max) | Mean links | Mean raw bytes read (ANN / exhaustive) |
| --- | ---: | ---: | ---: | ---: |
| real-multi · 0.5% | 50.0 | 50.0 / 50 | 0.0 | 3,118,496 / 3,118,496 |
| real-multi · 1% | 100.0 | 100.0 / 100 | 0.0 | 6,210,336 / 6,210,336 |
| real-multi · 5% | 172.0 | 500.0 / 500 | 0.0 | 10,310,800 / 31,214,672 |
| real-multi · 25% | 425.0 | 2,500.0 / 2,500 | 0.0 | 24,730,960 / 156,371,776 |
| real-multi · 100% | 1,536.0 | 8,192.0 / 8,192 | 20,138.9 | 89,686,304 / 625,266,688 |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| real-multi | 41,120,000 | 625,266,688 | 687,472 | 669,421,888 | 1,837,166,592 |

### Thresholds missed

- real-multi at 100%: Recall@10 0.89062 < 0.95

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. Peak RSS covers the complete benchmark process, including index construction.
