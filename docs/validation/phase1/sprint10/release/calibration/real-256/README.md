# Sprint 10 · calibration

| Corpus and slot | Visible | Recall@10 | Top-128 coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| real-256 · 0.5% | 50 | 1.00000 | 1.00000 | 0.334 | 0.123 | 0.368× |
| real-256 · 1% | 100 | 1.00000 | 1.00000 | 0.260 | 0.204 | 0.785× |
| real-256 · 5% | 500 | 1.00000 | 1.00000 | 0.374 | 0.956 | 2.556× |
| real-256 · 25% | 2,500 | 1.00000 | 1.00000 | 1.831 | 3.948 | 2.156× |
| real-256 · 100% | 10,000 | 0.97813 | 0.97813 | 2.408 | 12.009 | 4.987× |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| real-256 | 1,440,000 | 30,720,000 | 687,472 | 34,900,224 | 120,139,776 |

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. Peak RSS covers the complete benchmark process, including index construction.
