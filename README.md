# OntoBase

**Grounded Context, Reasoning & Action Infra for the AI Agent Era.**  
面向 AI Agent 时代与高合规企业决策的新一代 **Rust 神经符号本体数据库（Neuro-Symbolic Ontology Database）**。

[![Rust Edition 2024](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](https://www.rust-lang.org/)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)
[![Architecture: v3.0](https://img.shields.io/badge/Architecture-v3.0%20Open--Core-brightgreen.svg)](./docs/architecture/00-Architecture-Overview.md)

---

## 为什么构建 OntoBase？

当前企业落地 AI Agent 与知识密集型系统普遍面临四大结构性鸿沟：
1. **数据开放 ≠ 语义开放**：传统湖仓只存行列，缺乏可推导、可版本化、可审计的领域语义；
2. **向量检索 ≠ 确定性推理**：纯向量 RAG 在多跳推理、高过滤率与时序演进下幻觉频发，外挂向量库则导致 MVCC 失步与幽灵节点；
3. **本体冷启动难、带环删改难**：人工维护本体成本高昂；传统增量物化在环路删除与多路径置信度融合上普遍存在数学漏洞或内存爆炸；
4. **Agent 行动缺护栏**：企业不敢把核心数据库写权限交给大模型，亟需前置校验、What-If 沙盘、人工审批（HITL）与防间接提示词注入的受控行动底座。

**OntoBase v3.0** 以「**公开开源主仓（Apache-2.0） + 独立商业私有仓（Enterprise）**」的 **同核双轨双仓架构（Single Core, Pluggable Plane）** 给出统一解法：

- **统一双格式极简存储**：双时态热 KV + 不可变统一段（`mmap CSR` / 纯 Rust 向量 / `Tantivy` 共置，段级 `LocalOrdinal` + 内存 `L0 Delta Adjacency Overlay`）+ 开放列存（Rust `Vortex` & `Apache Iceberg v3 Variant`）；
- **数学严密混合推理**：`L1`（OWL 2 QL 零物化重写）+ `L2`（Tarjan SCC 缩点分层：无环 **DBSP** + 带环 **RDFox 风格 FBF**，无 Trace 爆炸且彻底消除自支撑幽灵环）+ `L3`（Magic Sets / What-If 沙盘）；物化层采用严格半环 + 可逆计数证明袋，精算层支持 **Top-$k$ Proofs + WMC**；
- **纯 Rust 神经符号与多模态检索**：**Extended RaBitQ (1–9 bit)** + 原生 **ACORN-1** 穿透游走 + **MUVERA (ColBERT/ColPali)** 多向量 + **MRL** 截断；
- **AI-Native 读写行动全闭环**：`TBox/SHACL → XGrammar/LLGuidance` 受限解码写入、**Zep/Graphiti** 双时态 Agent 记忆、CSR 原生 **HippoRAG 2 (PPR) + G-Retriever (PCST)** Token 预算最优子图、**Native MCP** 与分级风险 `KBox` 沙箱。

---

## 物理双仓架构与 `OntoBaseBuilder` 扩展机制

本仓库是 **100% Apache-2.0 开源核心主仓库（`ontobase`）**，不包含任何闭源源码或残缺占位目录，开箱即可 `cargo build --workspace` 编译通过。

核心内核通过 `crates/ontobase-traits` 定义 6 大稳定插件 Trait，并通过 `crates/ontobase-runtime` 暴露 **`OntoBaseBuilder`** 依赖注入组装器：
- **开源单机版（本仓库内置默认组装）**：零外部依赖单二进制 + Rust/Python 嵌入式 SDK（`pip install ontobase`）；
- **商业集群版（独立私有下游仓库 `ontobase-enterprise`）**：以 Git Submodule / Cargo 依赖引入本仓库，仅通过 `OntoBaseBuilder` 替换注入 6 个云原生与企业治理 Trait 实现，**100% 复用网关、查询、推理、段格式与 MCP 协议，零代码分叉**。

| 插件 Trait 边界 | 开源主仓默认实现（本仓库 · Apache-2.0） | 独立商业仓扩展实现（下游私有仓 · Enterprise） |
|---|---|---|
| `StorageBackend` | 本地 `Fjall` 双时态 KV + 本地不可变 Segment + `Vortex`/`Iceberg` | **Zero-Disk `SlateDB` on S3** + NVMe 缓存 + Group Commit + 盐化超级节点 |
| `CatalogControlPlane` | 本地原子 WAL 清单（单机 `AS OF VERSION` & 单分支） | `OpenRaft` 元数据共识组、Per-Tenant TBox、类 Git 多分支与蓝绿切换 |
| `ReasoningScheduler` | 进程内独立异步线程池（低内存 FBF 优先） | 弹性分布式 IVM 推理池、蓝绿影子流水线、Schema Induction |
| `SecurityEvaluator` | `Namespace` + 可变长 `PolicyTagSet` + 完整证明树 | **Inference-Proof ReBAC**（Zanzibar 融合）、BYOK KMS、不可篡改审计链 |
| `ActionRuntime` | 同步确定性 `Wasmtime` 沙箱 + 风险/污点拦截契约 | **HITL 人工审批状态机**、**Outbox/Saga 补偿**、A2A 事件订阅 |
| `FederationProvider` | 本地 Parquet/Vortex/Iceberg 读写 + 嵌入式 `Stream-to-State` | **OBDA 存量库零搬迁联邦**、Kafka/MQTT 桥接、ClickHouse/GreptimeDB 下推 |

---

## 架构与启动开发文档导航

> **首次开发必读**：启动编写第一行代码前，请务必通读 [`AGENTS.md`](./AGENTS.md)、核心架构文档、ADR 架构决策记录与 Phase 0 实施计划。

### 1. 工程规约、许可证与协作入口
- [AGENTS.md](./AGENTS.md) — **研发团队与 AI 编程助手总规约**（双仓依赖铁律、数学红线、编码位宽契约、测试与 `cargo-deny` 门禁）
- [CONTRIBUTING.md](./CONTRIBUTING.md) — 开源协作流程、DCO 签名规范与 Apache-2.0 洁净守则
- [SECURITY.md](./SECURITY.md) — 安全披露流程与 Inference-Proof / Indirect Prompt Injection 安全红线
- [LICENSE](./LICENSE) & [deny.toml](./deny.toml) — Apache-2.0 许可证与 `cargo-deny` 依赖合规防火墙

### 2. 核心架构设计文档（v3.0）
- [00-Architecture-Overview.md](./docs/architecture/00-Architecture-Overview.md) — 同核双轨双仓战略、八大破局、四平面拓扑与 Workspace 规划
- [01-Ontology-Metamodel-and-Storage.md](./docs/architecture/01-Ontology-Metamodel-and-Storage.md) — 本体六元模型、零矛盾物理编码、双时态主键与双格式收束存储
- [02-Hybrid-Reasoning-and-Provenance.md](./docs/architecture/02-Hybrid-Reasoning-and-Provenance.md) — SCC 分层 DBSP+FBF 增量推理、严格半环、可逆证明袋与 ReBAC
- [03-Vector-and-Neuro-Symbolic-Search.md](./docs/architecture/03-Vector-and-Neuro-Symbolic-Search.md) — 纯 Rust 向量内核、Extended RaBitQ、ACORN-1、MUVERA 与 MRL
- [04-TimeSeries-and-Temporal-Ontology.md](./docs/architecture/04-TimeSeries-and-Temporal-Ontology.md) — 双时态 Agent 记忆引擎、`Stream-to-State` 桥接与外部 TSDB 联邦
- [05-Algorithmic-Optimizations-and-Cluster-Ops.md](./docs/architecture/05-Algorithmic-Optimizations-and-Cluster-Ops.md) — 双层编译、超级节点治理、Zero-Disk 运维与四维可复现评测
- [06-Ontology-Evolution-Federation-and-Agent-API.md](./docs/architecture/06-Ontology-Evolution-Federation-and-Agent-API.md) — AI-Native 读写闭环、PPR/PCST、HITL/Saga、污点防护、Git 分支与 OBDA

### 3. 架构决策记录（ADRs）
- [ADR-001](./docs/adr/ADR-001-Open-Core-Single-Core-Dual-Track.md) — 同核双轨物理双仓策略、6 大 Trait 边界与 `OntoBaseBuilder` 依赖注入
- [ADR-002](./docs/adr/ADR-002-Two-Format-Storage-And-Zero-Disk-Cloud.md) — 两套物理格式收束、双时态主键与 Zero-Disk 云原生存储路线
- [ADR-003](./docs/adr/ADR-003-Hybrid-Incremental-Reasoning-DBSP-FBF.md) — SCC 分层 DBSP + FBF 混合增量推理与可逆证明袋半环
- [ADR-004](./docs/adr/ADR-004-Pure-Rust-Vector-And-AI-Native-Loop.md) — 放弃 C++ `usearch` 黑盒、纯 Rust Extended RaBitQ/ACORN/MUVERA 与 AI 读写闭环
- [ADR-005](./docs/adr/ADR-005-Security-ReBAC-And-Taint-Escalation.md) — 废除 `32-bit SecMask`、Inference-Proof ReBAC 与间接提示词注入污点升级
- [ADR-006](./docs/adr/ADR-006-Sprint1-Encoding-and-Federation-Contract.md) — Sprint 1 的浮点规范化、每谓词十进制尺度及轻量联邦句柄

### 4. 实施计划与远期演进
- [PHASE0-IMPLEMENTATION-PLAN.md](./docs/roadmap/PHASE0-IMPLEMENTATION-PLAN.md) — **Phase 0（0–4 个月开源单机极速内核）逐 Sprint 工程拆解、Trait & Builder 骨架与 DoD 验收标准**
- [LONG-TERM-OPTIONAL-ROADMAP.md](./docs/roadmap/LONG-TERM-OPTIONAL-ROADMAP.md) — 远期可选自研模块（Multi-Raft、独立 TSDB、嵌套流 DBSP 等）的量化触发阈值与演进评估标准
