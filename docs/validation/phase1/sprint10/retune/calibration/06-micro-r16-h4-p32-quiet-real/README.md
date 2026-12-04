# Sprint 10 · calibration

| Corpus and slot | Visible | Raw doc cap | Recall@10 | Top-C coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| real-multi · 0.5% | 50 | 50 | 1.00000 | 1.00000 | 4.027 | 4.604 | 1.143× |
| real-multi · 1% | 100 | 100 | 1.00000 | 1.00000 | 8.027 | 7.990 | 0.995× |
| real-multi · 5% | 500 | 172 | 0.98750 | 0.98750 | 42.611 | 130.608 | 3.065× |
| real-multi · 25% | 2,500 | 425 | 0.97500 | 0.97500 | 37.904 | 198.388 | 5.234× |
| real-multi · 100% | 10,000 | 1,536 | 0.97813 | 0.97813 | 131.090 | 757.931 | 5.782× |

| Corpus and slot | Mean documents reranked | Scored (mean / max) | Mean links | Mean raw bytes read (ANN / exhaustive) |
| --- | ---: | ---: | ---: | ---: |
| real-multi · 0.5% | 50.0 | 50.0 / 50 | 0.0 | 3,118,496 / 3,118,496 |
| real-multi · 1% | 100.0 | 100.0 / 100 | 0.0 | 6,210,336 / 6,210,336 |
| real-multi · 5% | 172.0 | 500.0 / 500 | 0.0 | 10,310,800 / 31,214,672 |
| real-multi · 25% | 425.0 | 2,500.0 / 2,500 | 0.0 | 24,730,960 / 156,371,776 |
| real-multi · 100% | 1,536.0 | 8,192.0 / 8,192 | 9,211.7 | 89,613,504 / 625,266,688 |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| real-multi | 41,120,000 | 625,266,688 | 3,395,520 | 672,129,920 | 1,819,422,720 |

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. The byte counts describe original vector payloads read by the timed query paths. Independent f64 and per-candidate verification runs outside those timers. Peak RSS covers the complete benchmark process, including index construction.
