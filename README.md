<div align="center">

# OntoBase

### **The Neuro-Symbolic & Actionable Ontology Database**
Formal reasoning, bitemporal evolution, multimodal grounding, and guarded actions in a single zero-GC Rust kernel.

**English** · [简体中文](./README.zh-CN.md)

[![Rust](https://img.shields.io/badge/Built%20with-Rust-orange?logo=rust)](https://www.rust-lang.org/)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)
[![CI](https://github.com/MoSurge/OntoBase/actions/workflows/ci.yml/badge.svg)](https://github.com/MoSurge/OntoBase/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/MoSurge/OntoBase?color=brightgreen)](https://github.com/MoSurge/OntoBase/releases)

[Why Ontology](#why-an-ontology-database) · [Comparison](#how-ontobase-compares) · [Architecture](#architecture) · [Capabilities](#core-capabilities) · [Quickstart](#quickstart) · [Use Cases](#use-cases) · [Open Core](#open-source-and-enterprise) · [Community](#documentation-and-community)

</div>

---

## Why an Ontology Database

**OntoBase is not another document knowledge base or RAG wrapper—it is a native ontology database engineered from first principles for enterprise decision intelligence and autonomous AI agents.**

Conventional knowledge bases, vector stores, and loosely typed graphs operate at the level of *storage and similarity lookup*. They store text chunks or unconstrained entity links, but cannot represent a domain's formal concepts, causal rules, integrity contracts, temporal evolution, or action guardrails. Once applications move into high-compliance decisions or agentic execution, a knowledge base without an ontology kernel hits structural walls: semantic ambiguity, logical hallucinations, conflicting historical states, and read-only silos.

An **Ontology** is a formal, executable, evolving model of business reality. OntoBase embeds a complete **Six-Part Executable Ontology** directly inside the database kernel so semantics, logical reasoning, multimodal grounding, and guarded actions operate over one atomic source of truth:

| Ontology Primitive | Core Responsibility | Value for Enterprises & AI Agents |
|---|---|---|
| **Concepts (`TBox`)** | Defines class hierarchies, relation semantics, attributes, and inheritance | Establishes one shared, unambiguous domain language across teams, systems, and models |
| **Rules (`RBox`)** | Encodes declarative axioms and incremental reasoning rules | Automatically entails hidden multi-hop relations and risk paths with auditable proofs |
| **Contracts (`CBox`)** | Enforces closed-world SHACL validation at write time | Blocks invalid states, dirty writes, and LLM extraction hallucinations before commit |
| **Bitemporal Facts (`ABox`)** | Tracks both business valid time and system transaction time natively | Distinguishes historical truth from current state with semantic time travel |
| **Neural Anchors (`A⁺`)** | Grounds dense vectors and full-text directly on ontology entities | Bridges unstructured perception and symbolic logic with zero dual-write ghost data |
| **Guarded Actions (`KBox`)** | Binds executable operations, What-If simulation, and safety gates to domain objects | Elevates the ontology from passive read-only knowledge into an auditable decision core |

> In short: a knowledge base answers *"which text chunk looks similar?"* — **OntoBase** answers *"given formal domain semantics, logical rules, and historical state, what is true right now, why is it entailed, and what guarded action is permitted next?"*

---

## How OntoBase Compares

Ontology technology has evolved across Semantic Web stores, semantic metric layers, closed commercial operational platforms, and GraphRAG toolkits—yet each category leaves critical gaps between formal rigor, dynamic mutation, multimodal AI, actionability, and openness:

| Dimension | Traditional Triplestores / OWL Reasoners | Virtual / Metric Semantic Layers | Closed Commercial Operational Ontology Platforms | Loose Knowledge Graphs / GraphRAG Tools | **OntoBase** |
|---|---|---|---|---|---|
| **Formal Ontology & Reasoning** | Supports OWL/RDF standards, mostly batch-oriented; frequent deletes can trigger retraction stalls or cyclic ghost loops | Maps BI fields and SQL rewrites; lacks deep graph topology and recursive logical entailment | Strong operational object/action workflows, but lacks standard formal logical reasoning and automatic proof chains | Weak-schema entity-edge extraction with little formal ontology or verifiable derivation | **Six-part executable kernel**: hierarchy rewriting, hybrid acyclic/cyclic incremental reasoning, and auditable proofs (`EXPLAIN REASONING`) |
| **Write Validation & Governance** | Open-world defaults make blocking missing fields and contract violations difficult | Relies on upstream warehouse hygiene without graph-level closed-world enforcement | Heavy proprietary governance workflows with high customization and migration cost | Stores noisy extractions as-is, accumulating contradictions over time | **Closed-world SHACL contracts**: pre-write incremental validation plus paraconsistent conflict quarantine |
| **Dynamic Updates & Bitemporality** | Optimized for static knowledge publishing; rarely offers native bitemporal history | Reflects underlying warehouse snapshots without native temporal relation evolution | Tracks select operational state inside a heavy proprietary runtime | Incremental updates leave stale links and conflicting old/new facts | **Native bitemporal engine**: automatic state evolution across valid and transaction time with point-in-time replay |
| **Neuro-Symbolic Multimodality** | No native vector retrieval; external glue layers introduce cross-store consistency gaps | Focused on structured BI metrics rather than unstructured multimodal evidence | Requires closed ecosystem add-ons for multimodal workflows | Separate vector and graph stores suffer recall collapse under strict filters and ghost reads | **Cross-modal atomic snapshots**: graph topology, filtered dense vectors, and full-text share one MVCC version |
| **Actionability & Simulation** | Read-only semantic query store; no native action modeling or hypothesis testing | Read-only analytics layer with no guarded write-back loop | Core strength (objects-relations-actions), but locked into costly closed platforms | Q&A helper only; lacks safe write-back and consequence simulation | **Actionable ontology**: built-in What-If sandboxes, deterministic Wasm execution, and mandatory taint escalation |
| **Openness & Footprint** | Heavy JVM stacks with GC pauses and high manual ontology-authoring cost | Requires large data-warehouse infrastructure and specialized modeling teams | Closed-source lock-in, heavy deployment, and steep licensing cost | Easy to prototype, hard to harden into a governed system of record | **Apache-2.0 · Pure Rust · Zero-GC**: single binary and embedded Python/Rust SDKs with constrained-decoding schema export |

**Three generational shifts in one engine:**
1. **Modernizing Formal Ontologies**: Keeps formal semantics and provable reasoning while solving dynamic cyclic retraction, bitemporal history, closed-world validation, zero-GC performance, and native multimodal search.
2. **Opening Operational Ontologies**: Combines the object-relation-rule-action decision loop with formal reasoning, open formats, and a zero-lock-in Apache-2.0 core.
3. **Moving Beyond Knowledge Bases & GraphRAG**: Replaces loose text-chunk repositories with an executable, verifiable world model trusted by both enterprise systems and AI agents.

---

## Architecture

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./docs/assets/architecture-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./docs/assets/architecture-light.svg" />
  <img alt="OntoBase Architecture — Six-Part Executable Ontology Kernel" src="./docs/assets/architecture-light.svg" width="100%" />
</picture>

---

## Core Capabilities

- **Formal Reasoning & Auditable Provenance**: Supports class/property hierarchy rewriting, acyclic and cyclic incremental materialization without self-supporting ghost cycles, reversible semiring proof scores (Viterbi, Gödel, Tropical), exact shared-event WMC, paraconsistent conflict quarantine, and adaptive `owl:sameAs` equivalence clusters with lossless unmerge.
- **Native Bitemporal Time Travel**: Tracks both business valid time and system transaction time across stated facts, inferred closures, conflicts, and multimodal indexes—enabling exact historical replay and regulatory auditing.
- **Cross-Modal Atomic Snapshots & Low-Friction Authoring**: Unifies bidirectional graph CSR, filtered dense vector search, and full-text retrieval under a single MVCC snapshot with zero ghost nodes. Exports ontology definitions and SHACL constraints as constrained-decoding grammars (EBNF) and JSON Schema to eliminate structural extraction hallucinations.
- **Actionable Ontology with Built-In Guardrails**: Evaluates request-scoped What-If hypotheses without touching persistent state, executes candidate mutations inside a deterministic Wasm sandbox with atomic idempotent commits, and enforces a mandatory taint floor that escalates `ExternalUntrusted`-influenced `AUTO_COMMIT` actions to human approval.
- **Grounded World Model for AI Agents**: Delivers connected, authorized, strictly token-budgeted ontology subgraphs (PPR + PCST) and exposes native **MCP (Model Context Protocol)** tools (`onto_ground_entities`, `onto_expand_context`, `onto_simulate_hypothesis`, `onto_invoke_action`) over stdio and Streamable HTTP.
- **Pure Rust & Pluggable Open Architecture**: Built in Rust (Edition 2024) with zero JVM/GC pauses. Runs as a zero-dependency standalone binary or embedded Rust/Python SDK, supports SQL:2023 PGQ and ISO GQL graph-pattern subsets, integrates with Apache Arrow, and decouples storage, catalog, reasoning, security, action, and federation behind six clean extension traits.

---

## Quickstart

### Install the Python SDK

**OntoBase v0.4.0** adds opt-in caching for authorized views, indexed SPARQL queries and retrieval of complete evidence chains. You can also pin a lake archive with a revocable handle and choose high-recall or exact dense vector search. See the [performance and correctness results](docs/validation/phase2/sprint16/product/README.md).

On Windows x64 or Linux x86_64 (glibc 2.28+), use standard CPython 3.11–3.15 to install the embedded engine from PyPI and check its native version.

```shell
python -m pip install ontobase==0.4.0
python -c "import ontobase; print(ontobase.__version__)"
```

### 5-Minute Verified Demo (Prebuilt Binary + Python Wheel)

From the repository root, download the latest GitHub Release manifest, then verify the CLI and wheel from that release. In Windows PowerShell, use `curl.exe` for the first command.

```shell
curl -fLO https://github.com/MoSurge/OntoBase/releases/latest/download/manifest.json
python quickstart/verify.py --artifacts https://github.com/MoSurge/OntoBase/releases/latest/download --manifest manifest.json
```

The verifier checks SHA-256, installs the engine in a fresh environment, exercises modeling, reasoning, MCP and guarded action replay, and checks the lake export and bundle restore after removing the source.

[Quickstart](quickstart/README.md) · [Latest release assets](https://github.com/MoSurge/OntoBase/releases/latest) · [Upgrade and recovery](docs/migration-v0.4.md)

### Agent integration examples

Connect Claude Desktop or Cursor over MCP, run schema-constrained extraction, audit an agent’s memory across time, or integrate the asynchronous SDK into a tool loop. Exchange RDF across three formats and query authorized temporal facts through the CLI and Python. [RDF and SPARQL example](examples/rdf-sparql/README.md) · [Examples and client compatibility](examples/README.md) · [Release automation and wheel verification](release/README.md#release-automation)

### Build & Test from Source

Requires Rust `1.90+` (Edition 2024):

```shell
git clone https://github.com/MoSurge/OntoBase.git
cd OntoBase
cargo test --workspace
```

### Reproducible Benchmarks

The seven release panels cover cyclic updates, filtered ANN, equal-token QA, crash recovery and MVCC, multimodal vectors, memory and telemetry, and archive recovery. Prepare the frozen vector inputs and the external Vortex and Iceberg readers listed in the benchmark guide before running the scaled CI profile.

```shell
python benches/run.py --suite all --profile ci --seed 42 --vector-inputs target/phase1/sprint10 --output results/ci
```

[v0.2 commands, datasets and measured results](docs/validation/phase1/v0.2-rc/benchmarks.md) · [v0.1 report](docs/validation/sprint8/week16/README.md)

---

## Use Cases

- **Enterprise Decision Intelligence**: Unify customers, orders, supply chains, contracts, and compliance rules under one executable semantic model supporting live reasoning, What-If simulation, and guarded operational actions.
- **Financial Risk & Regulatory Compliance**: Traverse deep ownership, guarantee, and transaction networks under high-frequency updates with auditable proof chains, historical point-in-time replay, and inference-proof access control.
- **Life Sciences & Biomedical Discovery**: Anchor targets, pathways, molecules, clinical trials, and multimodal literature onto a rigorous biomedical ontology combining cross-modal search with verifiable causal reasoning.
- **Industrial Digital Twins & Operations**: Map physical topologies, domain mechanics, and live telemetry state transitions into root-cause reasoning and guarded remediation workflows.
- **High-Assurance AI Agent World Models**: Equip production agents with strict schema boundaries, bitemporal state tracking, provable context assembly, and prompt-injection-resistant action gates.

---

## Open Source and Enterprise

OntoBase follows an **Open-Core** model. This repository (**Apache-2.0**) delivers the complete, standalone ontology database engine for single-node services and embedded production workloads. For large-scale, multi-team enterprise deployments, **OntoBase Enterprise** builds directly on the same open core:

| Capability | OntoBase OSS (This Repository · Apache-2.0) | OntoBase Enterprise (Planned) |
|---|---|---|
| **Ontology Engine** | Complete six-part kernel: incremental reasoning, SHACL, bitemporal snapshots, multimodal search, What-If, Wasm actions, Native MCP | 100% shared open core with seamless upgrade from single-node data |
| **Deployment & Scale** | Standalone binary & embedded Rust/Python SDKs with zero external dependencies | Cloud-native distributed high-availability clusters, elastic scaling, and massive bulk ingestion |
| **Governance & Evolution** | Single-instance snapshots and historical replay | Strong multi-tenant isolation, Git-like collaborative ontology branching, and zero-downtime rule transitions |
| **Security & Compliance** | Namespace isolation, policy-tag filtering, inference-proof authorization, and full proof lineage | Fine-grained enterprise relationship access control, BYOK encryption, and compliance audit trails |
| **Actions & Data Integration** | Deterministic Wasm sandbox, idempotent commits, and taint escalation floor | Human-in-the-loop approval workflows, external transactional orchestration, and zero-copy enterprise data federation |

---

## Documentation and Community

OntoBase is licensed under the permissive [Apache License 2.0](./LICENSE).

- **Releases & Changelog**: [GitHub Releases](https://github.com/MoSurge/OntoBase/releases) · [CHANGELOG.md](./CHANGELOG.md)
- **Architecture & ADRs**: [Architecture Overview](./docs/architecture/00-Architecture-Overview.md) · [ADR Directory](./docs/adr/)
- **Benchmarks & Quickstart**: [v0.2 Benchmark Evidence](./docs/validation/phase1/v0.2-rc/benchmarks.md) · [Quickstart Guide](./quickstart/README.md) · [Benchmark Runner](./benches/README.md)
- **Contributing & Governance**: [CONTRIBUTING.md](./CONTRIBUTING.md) · [SECURITY.md](./SECURITY.md) · [AGENTS.md](./AGENTS.md)

If OntoBase resonates with your work, consider starring the repository to support the project.
