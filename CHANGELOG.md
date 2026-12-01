# OntoBase release notes

## v0.1.0 Release Candidate

The Phase 0 candidate is a single-node ontology database for embedded Python
applications and local services. The same source commit and business instant
can be used to read graph facts, authorized proofs, text and vectors, and to
simulate or request an action.

| Area | Available in this candidate |
| --- | --- |
| Modeling and storage | Versioned ontology, SHACL validation, bitemporal facts, immutable graph segments, branch snapshots and local WAL recovery |
| Reasoning | Query-time hierarchy rewriting, incremental acyclic and recursive rules, reversible proof scores, authorized explanations, conflict isolation and What-If |
| Retrieval | Graph joins, filtered dense-vector search, full text, PPR rankings and connected PCST contexts with a serialized token budget |
| Interfaces | PGQ/GQL graph-pattern subsets, four MCP tools over stdio or loopback HTTP, synchronous and asynchronous Python |
| Actions | Deterministic Wasm candidates, approval for externally influenced actions, branch CAS, and effect/receipt persistence in one batch |

On broad vector filters, the one-hop search also seeds its beam from bounded,
evenly spaced ranks in the authorized rows. This recovers a missed neighborhood
in the 50% filtered, seed-42 regression while honoring the caller's score budget.

**Installation.** The local candidate contains a native CLI and a full-engine
`cp310-abi3` wheel for each of Windows x64 and Linux x86_64 (glibc 2.28+).
The supported Python matrix is conventional CPython 3.11–3.15. Each wheel
carries the project license and third-party notices. Distribute the accompanying
license and notices with the CLI.
[Asset manifest](release/v0.1/manifest.json) · [SHA-256 sums](release/v0.1/SHA256SUMS) ·
[Third-party notices](release/v0.1/THIRD-PARTY-NOTICES.txt) · [Rust library notices](release/v0.1/RUST-STDLIB-NOTICES.html)

**Scope.** PGQ and GQL support the graph patterns and typed property projections
listed in ADR-016. Unsupported syntax yields a structured diagnostic. Historical
inference reads use the pinned schema and rule program. External action inputs
carry their trust through grounding, expansion and simulation. HTTP deployments
use a bearer-authenticated loopback listener. [Protocol and SDK contract](docs/adr/ADR-016-Protocol-and-Embedded-SDK.md)

**Evidence.** The Quickstart runs the installed Python engine and the CLI in a
temporary database. The benchmark report includes per-case results, corpus
provenance, hardware, seeds, and separate retrieval and generation metrics.
[Quickstart](quickstart/README.md) · [Public v0.1 report](docs/validation/sprint8/week16/README.md)
