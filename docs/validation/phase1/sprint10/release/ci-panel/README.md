# Sprint 10 · ci release

| Corpus and slot | Visible | Recall@10 | Top-128 coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| synthetic-ci-multi · 0.5% | 10 | 1.00000 | 1.00000 | 0.138 | 0.130 | 0.942× |
| synthetic-ci-multi · 1% | 20 | 1.00000 | 1.00000 | 0.281 | 0.274 | 0.975× |
| synthetic-ci-multi · 5% | 100 | 1.00000 | 1.00000 | 1.380 | 1.358 | 0.984× |
| synthetic-ci-multi · 25% | 500 | 1.00000 | 1.00000 | 4.515 | 5.893 | 1.305× |
| synthetic-ci-multi · 100% | 2,000 | 1.00000 | 1.00000 | 12.331 | 19.623 | 1.591× |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| synthetic-ci-multi | 4,128,000 | 8,074,752 | 137,504 | 12,793,088 | 34,500,608 |

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. Peak RSS covers the complete benchmark process, including index construction.
