# OntoBase release notes

## v0.4.3 (2027-01-02)

- Use `OntoBaseBuilder::build_with_text_analyzers` to share a registry across source authorization, extraction, entity grounding and memory recall. Grounding uses the analyzer of each visible sealed text slot. Missing registrations and mixed visible epochs still fail closed.

## v0.4.2 (2026-12-27)

- Run SPARQL 1.2 queries and export RDF directly from an `OntoBase` host. The embedded APIs share the same authorization, governance views, deadlines and optional projection cache.
- Register versioned Tantivy text analyzers for OSEG sealing and snapshot search. Hot and sealed rows share one BM25 corpus. Queries reject unknown or mismatched analyzer epochs. The default analyzer retains the v0.4.1 layout.

## v0.4.1 (2026-12-26)

- Security fix for `ontobase-kbox`. Upgrade `wasmtime` from `36.0.24` to `36.0.25` to address [RUSTSEC-2026-0691](https://rustsec.org/advisories/RUSTSEC-2026-0691.html) and [RUSTSEC-2026-0693](https://rustsec.org/advisories/RUSTSEC-2026-0693.html).

## v0.4.0 (2026-12-16)

- Add opt-in, quota-limited reuse for authorized views and point-in-time SPARQL indexes. The default governance policy and the ten-second SPARQL default remain in place.
- Use visible adjacency indexes and bounded whole-chain evidence retrieval. Schema hints are optional. Results from the new selection API are feasible trees.
- Add short-lived, revocable lake pins and explicit high-recall and exact dense vector modes. Existing OSEG rev 3 segments remain readable.
- Expose the native build version as `ontobase.__version__` and keep the existing six-plugin assembly compatible.

[Upgrade and recovery](docs/migration-v0.4.md) · [Local validation](docs/validation/phase2/sprint16/product/README.md) · [SBOM](release/v0.4/sbom.cdx.json)

## v0.3.1 (2026-12-09)

- Retry GitHub API reads for a bounded time after creating a release draft, uploading assets and publishing the release. Metadata and digest conflicts still fail immediately.
- Update the English and Chinese READMEs with PyPI installation instructions and a five-minute check that uses the manifest from the same GitHub Release as the CLI and wheel.
- Switch the wheel release target from TestPyPI to production PyPI (`pypi.org`) through the existing protected workflow.

## v0.3.0 (2026-12-07)

- Import and export bounded profiles of N-Triples, Turtle and JSON-LD 1.1. Independent RDF assertions preserve lexical form, datatype, provenance and valid time through reasoning, branch copies and bundle recovery. Import uses the host's write, SHACL and managed-slot checks.
- Query authorized facts with the read-only SPARQL profile. Select the default global governance policy for v0.2 compatibility or request the authorized-domain view for caller-scoped conflict evaluation. The CLI, typed Python SDK and scoped MCP extension share these boundaries.
- Six interchangeable Rust plugins retain their published source contracts. The freeze covers existing exhaustive matches, struct literals, method defaults, recovery bytes and the six-field builder. Extension capabilities retain their scoped errors.
- The release workflow checks typed full-engine wheels, Cargo source archives and five local examples. The equal-token QA benchmark records raw generations and a separately scored official-template panel with a pinned local GGUF.

[RDF and SPARQL example](examples/rdf-sparql/README.md) · [Upgrade and recovery](docs/migration-v0.3.md) · [Plugin and benchmark contracts](docs/adr/ADR-023-Trait-Stability-and-v030-Release.md)

## v0.2.0 (2026-12-05)

| Area | Changes since v0.1.0 |
| --- | --- |
| Extraction and actions | The host validates constrained output before interning values. Automatic identity resolution requires an authorized type and a unique identity key. Ambiguous candidates enter review. Resuming an approval rechecks the snapshot and write authority. |
| Multimodal search | OSEG v1 adds revision-3 model slots for MUVERA multi-vector search, MRL prefix ranking with full-dimensional reranking, 1–9 bit Extended RaBitQ and binary Tanimoto. Existing graph and vector segments remain readable. |
| Memory and telemetry | Episodic, Semantic and Procedural memory share bitemporal visibility. Managed predicates atomically close and reopen intervals. The stream bridge checks event-time gaps and dwell, and commits a transition with its input receipt. |
| Archive and recovery | Vortex warm blocks promote core and sufficiently frequent properties. One catalog publication binds three Iceberg v3 snapshots, Variant overflow and Puffin indexes. A self-contained branch bundle restores retained history and the unsealed overlay into an empty target. |
| Query and SDK | PGQ/GQL accept anchored, single-predicate directed repetitions with constant bounds up to eight hops. Authorization and the common valid-time interval apply at every hop. The CLI, MCP and Python expose scoped archive operations. |

The warm writer implements the documented VTXF v1 subset without cascaded compression. The equal-token QA panel reports retrieval and evidence metrics. Generation EM/F1 requires a separately supplied local GGUF model. OntoBase v0.2.0 supports Windows x64 and Linux x86_64 with glibc 2.28 or later, using a native CLI and full-engine CPython ABI3 wheel.

[Asset manifest](release/v0.2/manifest.json) · [Checksums](release/v0.2/SHA256SUMS) · [SBOM and license reconciliation](release/v0.2/license-check.json) · [Benchmark evidence](docs/validation/phase1/v0.2-rc/benchmarks.md) · [Upgrade and recovery](docs/migration-v0.2.md)

## v0.1.0 (2026-12-02)

The Phase 0 release delivers a single-node ontology database for embedded Python
applications and local services. The same source commit and business instant
can be used to read graph facts, authorized proofs, text and vectors, and to
simulate or request an action.

| Area | Available in v0.1.0 |
| --- | --- |
| Modeling and storage | Versioned ontology, SHACL validation, bitemporal facts, immutable graph segments, branch snapshots and local WAL recovery |
| Reasoning | Query-time hierarchy rewriting, incremental acyclic and recursive rules, reversible proof scores, authorized explanations, conflict isolation and What-If |
| Retrieval | Graph joins, filtered dense-vector search, full text, PPR rankings and connected PCST contexts with a serialized token budget |
| Interfaces | PGQ/GQL graph-pattern subsets, four MCP tools over stdio or loopback HTTP, synchronous and asynchronous Python |
| Actions | Deterministic Wasm candidates, approval for externally influenced actions, branch CAS, and effect/receipt persistence in one batch |

On broad vector filters, the one-hop search also seeds its beam from bounded,
evenly spaced ranks in the authorized rows. This recovers a missed neighborhood
in the 50% filtered, seed-42 regression while honoring the caller's score budget.

**Installation.** The v0.1.0 release provides a native CLI and a full-engine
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
