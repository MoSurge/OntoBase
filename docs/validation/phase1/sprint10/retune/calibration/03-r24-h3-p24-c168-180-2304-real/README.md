# Sprint 10 · calibration

| Corpus and slot | Visible | Raw doc cap | Recall@10 | Top-C coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| real-multi · 0.5% | 50 | 50 | 1.00000 | 1.00000 | 4.220 | 4.070 | 0.964× |
| real-multi · 1% | 100 | 100 | 1.00000 | 1.00000 | 8.151 | 7.862 | 0.965× |
| real-multi · 5% | 500 | 168 | 0.96875 | 0.96875 | 15.561 | 40.216 | 2.584× |
| real-multi · 25% | 2,500 | 450 | 0.98750 | 0.98750 | 38.742 | 195.196 | 5.038× |
| real-multi · 100% | 10,000 | 1,800 | 0.95312 | 0.95312 | 161.291 | 752.513 | 4.666× |

| Corpus and slot | Mean documents reranked | Scored (mean / max) | Mean links | Mean raw bytes read (ANN / exhaustive) |
| --- | ---: | ---: | ---: | ---: |
| real-multi · 0.5% | 50.0 | 50.0 / 50 | 0.0 | 3,118,496 / 3,118,496 |
| real-multi · 1% | 100.0 | 100.0 / 100 | 0.0 | 6,210,336 / 6,210,336 |
| real-multi · 5% | 168.0 | 500.0 / 500 | 0.0 | 9,968,736 / 31,214,672 |
| real-multi · 25% | 450.0 | 2,500.0 / 2,500 | 0.0 | 26,021,216 / 156,371,776 |
| real-multi · 100% | 1,800.0 | 8,192.0 / 8,192 | 22,784.9 | 104,749,152 / 625,266,688 |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| real-multi | 41,120,000 | 625,266,688 | 687,472 | 669,458,752 | 1,818,869,760 |

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. Peak RSS covers the complete benchmark process, including index construction.
