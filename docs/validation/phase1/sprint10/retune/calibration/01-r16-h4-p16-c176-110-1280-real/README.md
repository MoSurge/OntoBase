# Sprint 10 · calibration

| Corpus and slot | Visible | Raw doc cap | Recall@10 | Top-C coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| real-multi · 0.5% | 50 | 50 | 1.00000 | 1.00000 | 4.481 | 4.287 | 0.957× |
| real-multi · 1% | 100 | 100 | 1.00000 | 1.00000 | 7.846 | 7.820 | 0.997× |
| real-multi · 5% | 500 | 176 | 0.96250 | 0.96250 | 15.867 | 38.811 | 2.446× |
| real-multi · 25% | 2,500 | 275 | 0.94375 | 0.94375 | 24.808 | 201.187 | 8.110× |
| real-multi · 100% | 10,000 | 1,100 | 0.93125 | 0.93125 | 97.864 | 1292.257 | 13.205× |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| real-multi | 20,640,000 | 625,266,688 | 687,472 | 648,810,816 | 1,801,396,224 |

### Thresholds missed

- real-multi at 25%: Recall@10 0.94375 < 0.95
- real-multi at 100%: Recall@10 0.93125 < 0.95

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. Peak RSS covers the complete benchmark process, including index construction.
