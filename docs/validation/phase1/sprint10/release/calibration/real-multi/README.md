# Sprint 10 · calibration

| Corpus and slot | Visible | Recall@10 | Top-128 coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| real-multi · 0.5% | 50 | 1.00000 | 1.00000 | 17.172 | 15.169 | 0.883× |
| real-multi · 1% | 100 | 1.00000 | 1.00000 | 26.457 | 27.033 | 1.022× |
| real-multi · 5% | 500 | 0.92188 | 0.92188 | 43.639 | 112.173 | 2.570× |
| real-multi · 25% | 2,500 | 0.88438 | 0.88438 | 48.717 | 518.587 | 10.645× |
| real-multi · 100% | 10,000 | 0.78750 | 0.78750 | 62.374 | 1969.245 | 31.572× |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| real-multi | 20,640,000 | 625,266,688 | 687,472 | 648,810,816 | 1,819,115,520 |

### Thresholds missed

- real-multi at 5%: Recall@10 0.92188 < 0.95
- real-multi at 25%: Recall@10 0.88438 < 0.95
- real-multi at 100%: Recall@10 0.78750 < 0.95

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. Peak RSS covers the complete benchmark process, including index construction.
