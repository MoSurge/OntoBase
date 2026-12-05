# Sprint 10 · calibration

| Corpus and slot | Visible | Raw doc cap | Recall@10 | Top-C coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| synthetic-multi · 0.5% | 100 | 100 | 1.00000 | 1.00000 | 3.189 | 1.357 | 0.426× |
| synthetic-multi · 1% | 200 | 176 | 1.00000 | 1.00000 | 3.295 | 2.370 | 0.719× |
| synthetic-multi · 5% | 1,000 | 176 | 1.00000 | 1.00000 | 4.027 | 12.250 | 3.042× |
| synthetic-multi · 25% | 5,000 | 550 | 1.00000 | 1.00000 | 16.443 | 64.930 | 3.949× |
| synthetic-multi · 100% | 20,000 | 1,280 | 0.97188 | 0.97188 | 34.880 | 244.435 | 7.008× |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| synthetic-multi | 41,280,000 | 324,364,800 | 1,374,932 | 371,287,680 | 962,002,944 |

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. Peak RSS covers the complete benchmark process, including index construction.
