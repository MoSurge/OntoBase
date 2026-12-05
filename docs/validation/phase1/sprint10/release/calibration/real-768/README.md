# Sprint 10 · calibration

| Corpus and slot | Visible | Recall@10 | Top-128 coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| real-768 · 0.5% | 50 | 1.00000 | 1.00000 | 0.070 | 0.072 | 1.029× |
| real-768 · 1% | 100 | 1.00000 | 1.00000 | 0.147 | 0.148 | 1.007× |
| real-768 · 5% | 500 | 1.00000 | 1.00000 | 0.424 | 0.677 | 1.597× |
| real-768 · 25% | 2,500 | 1.00000 | 1.00000 | 2.398 | 3.696 | 1.541× |
| real-768 · 100% | 10,000 | 0.97188 | 0.97188 | 3.469 | 11.171 | 3.220× |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| real-768 | 5,280,000 | 30,720,000 | 687,472 | 38,740,224 | 123,334,656 |

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. Peak RSS covers the complete benchmark process, including index construction.
