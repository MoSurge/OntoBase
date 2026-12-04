# Sprint 10 · calibration

| Corpus and slot | Visible | Recall@10 | Top-128 coverage | ANN P95, ms | Exact P95, ms | Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| real-512 · 0.5% | 50 | 1.00000 | 1.00000 | 0.129 | 0.069 | 0.535× |
| real-512 · 1% | 100 | 1.00000 | 1.00000 | 0.138 | 0.248 | 1.797× |
| real-512 · 5% | 500 | 1.00000 | 1.00000 | 0.324 | 0.850 | 2.623× |
| real-512 · 25% | 2,500 | 1.00000 | 1.00000 | 2.069 | 4.437 | 2.145× |
| real-512 · 100% | 10,000 | 0.98438 | 0.98438 | 3.087 | 11.844 | 3.837× |

| Corpus and slot | Coarse codes + row factors, bytes | Raw originals, bytes | Graph / routing block, bytes | OSEG, bytes | Peak RSS, bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| real-512 | 2,720,000 | 30,720,000 | 687,472 | 36,180,224 | 121,307,136 |

[Environment](environment.json) · [Per-slot measurements](summary.json) · [Gate verdict](gates.json)

Each compressed TSV contains query-level rankings, coverage, work and both latency samples. Peak RSS covers the complete benchmark process, including index construction.
