# OntoBase 总体系统架构与设计哲学

**版本**：v3.0（同核双轨生产架构版：开源单机核心 + 商业云原生集群、AI-Native 读写闭环、数学严密混合推理与极简物理存储收束）  
**开发语言**：Rust（Edition 2024，零 GC 停顿、内存安全、SIMD / 异步 IO 原生）  
**目标定位**：面向 AI Agent 时代与高合规企业决策的**神经符号本体数据库与语义操作系统（Grounded Context, Reasoning & Action Infra）**

---

## 1. 产品战略：同核双轨（Single Core, Pluggable Plane）

吸取传统多模数据库研发周期过长、开源生态空壳化与工程边界失控的行业教训，`OntoBase v3.0` 确立 **Open-Core 同核双轨架构**：

1. **开源单机版（OSS Core，Apache-2.0）—— 开发者增长引擎与事实标准**：
   - 形态：单二进制服务 + **进程内嵌入式 SDK（Rust / Python `pip install ontobase`）**，零外部依赖，5 分钟跑通本体建模、混合推理、GraphRAG 检索与 Native MCP 工具链。
   - 能力：完整包含本体六元模型、双时态热存、不可变 CSR/向量段、L1 重写 + L2 混合增量推理（DBSP + FBF）、SHACL 校验、次协调冲突隔离、HippoRAG 2 (PPR) / G-Retriever (PCST) 子图组装、XGrammar 受限解码模式导出、双时态 Agent 记忆与同步 Wasmtime Action 沙箱。
   - 边界：单机本地盘（`Fjall` + 本地 Segment + 本地 Vortex/Iceberg 导出），单台 128GB RAM + NVMe 服务器稳定支撑 **1~5 亿三元组 + 千万级向量**。

2. **商业集群版（Enterprise Cloud / Distributed）—— 企业高客单价护城河**：
   - 形态：基于 **Zero-Disk 对象存储优先（SlateDB 范式 on S3 + 本地 NVMe 缓存）+ OpenRaft 元数据控制面** 的云原生分布式集群，计算与推理层完全无状态弹性扩缩容。
   - 独占企业级治理能力：**Per-Tenant TBox 多租户与 BYOK 加密**、**Inference-Proof ReBAC 关系权限融合**、**类 Git 多分支协同与蓝绿零停机 `SchemaEpoch` 切换**、**HITL 人工审批 + Saga 外部动作补偿**、**Schema Induction 自动本体演化**、**Embedding 零停机灰度重嵌入**、**OBDA 存量库零搬迁联邦** 与 **分布式 Kafka/外部时序库 `Stream-to-State` 桥接**。

3. **架构铁律（严禁两套代码库分裂）**：
   - 开源版与商业版 **100% 共享核心内核 Crates**（编码、段格式、执行算子、推理算法、MCP 语义契约完全一致）；
   - 双路线仅通过 6 个标准 Rust `Trait` 插件边界解耦（`StorageBackend`、`CatalogControlPlane`、`ReasoningScheduler`、`SecurityEvaluator`、`ActionRuntime`、`FederationProvider`）；
   - 开发者在单机开源版构建的数据段、本体规则与 Wasm Action，**零代码改造、上传对象存储即可平滑升配商业集群版**。

---

## 2. 八大生产级架构破局（v3.0 纠偏与 AI-Native 升级）

| 关键挑战 | 传统方案 / 早期设计痛点 | OntoBase v3.0 核心架构解法 |
|---|---|---|
| **1. 数据开放 vs 语义开放** | 外部引擎（Trino/Spark/DuckDB）直读 Iceberg 丢失推理语义；多表原子提交在各类 Catalog 兼容性差 | **统一语义快照清单 + 双轨暴露**：在线走 Flight SQL / PGQ / GQL 网关重写；冷湖侧通过控制面语义清单绑定 `SchemaEpoch` 与 `Stated`/`Inferred`/`Variant` 快照，支持外部引擎零插件读取物化视图 |
| **2. 存储格式爆炸 vs 动态对象性能** | 同时维护 7 种物理格式导致 MVCC/GC/备份失控；宽表稀疏 NULL 或文档库整包写放大 | **2 套物理格式极简收束**：热层「细粒度双时态 KV + 不可变统一段（CSR/向量/全文共置，Segment 级 Ordinal）」；温冷层「Rust 原生 `Vortex` 列存 + `Iceberg v3 Variant` 自动列裂变」 |
| **3. 带环递归闭包删除回缩** | 单层整数计数 Z-set 在带环图上产生「自支撑幽灵环」死活删不掉；嵌套流 Trace 内存膨胀 $5\times \sim 10\times$ 劝退单机用户 | **L1 + L2(无环 DBSP + 带环 FBF) 混合引擎**：OWL 2 QL 零物化重写；无环规则用 DBSP Z-set；带环递归闭包采用 **RDFox 同款 FBF 无 Trace 算法**，内存极省且数学严密 |
| **4. 置信度虚高与推理越权侧信道** | Noisy-OR 违背半环分配律导致重复计分；吸收律直接进增量状态破坏减法可逆；32-bit 密级掩码装不下企业权限 | **代数严密半环 + Inference-Proof ReBAC**：物化层采用 Viterbi/Gödel 严格半环，精算层按需 **Top-$k$ Proofs + WMC**；增量态保留非吸收计数，吸收律仅在读视图化简；商业版融合 Zanzibar 关系权限图 |
| **5. AI 写入冷启动与上下文幻觉** | 本体人工维护成本极高；外挂向量库事务失步、高过滤召回坍塌；传统 k-hop 子图撑爆 Token 预算 | **AI-Native 读写双闭环**：写侧将 `TBox/SHACL` 编译为 **XGrammar/LLGuidance 受限解码** + **Zep/Graphiti 双时态 Agent 记忆**；读侧纯 Rust **Extended RaBitQ + ACORN-1 + MUVERA** + CSR 原生 **HippoRAG 2 (PPR) & G-Retriever (PCST)** |
| **6. 高频时序风暴 vs 造轮子陷阱** | 遥测直接写三元组导致词典与推理雪崩；从零自研全功能 TSDB 陷入低差异化研发黑洞 | **聚焦差异化 `Stream-to-State` 桥接器**：迟滞去抖算子将 $>99.9\%$ 噪声压缩为离散语义区间注入 ABox；轻度时序复用统一 `Vortex` 列块，高频海量时序在商业版联邦下推 ClickHouse/GreptimeDB |
| **7. 云原生分布式运维地狱** | 自研 Multi-Raft + Percolator 2PC + 分片 Split/Merge 占 60% 研发成本且难做 Serverless | **Zero-Disk 存算分离架构**：商业版采用 `SlateDB`（S3 原生 LSM）+ 本地 NVMe 缓存 + `OpenRaft` 轻控制面，计算与推理无状态弹性伸缩，天然支持零拷贝分支与 Scale-to-Zero |
| **8. Agent 高危动作与在线本体演进** | 改核心规则需全库停机；Wasm 沙箱无法与外部 ERP/API 共处同一 SSI 事务；Agent 裸写风险失控 | **类 Git 分支蓝绿切换 + HITL/Saga 行动层**：分支 `DIFF ENTAILMENT` 灰度验收、影子流水线微秒切换；KBox 区分风险等级，高危动作挂起 **HITL 人工审批**，外部副作用走 **Outbox/Saga 补偿** |

---

## 3. 云原生同核双轨四平面拓扑架构

```mermaid
flowchart TB
    subgraph AccessPlane["接入与 AI-Native 协议平面 (Stateless Gateway)"]
        GW["统一查询与协议网关\nSQL:2023 PGQ / ISO GQL | Arrow Flight SQL | Native MCP | SPARQL 1.2 (Phase 2)"]
        INGEST["AI-Native 写入管线\nTBox/SHACL -> XGrammar/LLGuidance 受限解码 | 实体消歧 | Stream-to-State 桥接"]
        SEC["安全与多租户平面\nOSS: Namespace + PolicyTagSet | ENT: Per-Tenant TBox + Inference-Proof ReBAC"]
    end

    subgraph ControlPlane["控制与语义目录平面 (CatalogControlPlane Trait)"]
        META["OSS: 本地原子 WAL 清单\nENT: OpenRaft 元数据共识组 (SchemaEpoch / SnapshotEpoch / Git 分支 / 蓝绿指针)"]
        TSO["HLC 混合逻辑时钟与统一语义快照清单"]
    end

    subgraph ComputePlane["混合计算、推理与行动平面 (Elastic Stateless Compute)"]
        OPT["双层查询编译器\nOLTP 快路径 (Plan Cache + OWL 2 QL 重写) | OLAP 预算受限 egglog + Wander Join"]
        EXEC["DataFusion 向量化混合执行器\nFree Join | CSR 原生 PPR / PCST | 超级节点双向翻转 | 溯源权限裁剪"]
        IVM["L2 混合增量推理引擎 (ReasoningScheduler Trait)\n无环 DBSP Z-set + 带环 FBF | 次协调冲突隔离 | Viterbi/Top-k WMC 溯源"]
        KBOX["KBox 行动运行时 (ActionRuntime Trait)\nOSS: Wasmtime 沙箱 | ENT: HITL 人工审批 + Outbox/Saga + A2A 事件订阅"]
    end

    subgraph StoragePlane["双格式收束分层存储平面 (StorageBackend Trait)"]
        HOT["热事务与不可变统一段\nOSS: Local Fjall + Local Segment\nENT: SlateDB (S3 LSM) + 本地 NVMe 缓存\n[段内共置: mmap CSR + 纯 Rust Extended RaBitQ/ACORN/MUVERA + Tantivy]"]
        COL["统一列存与开放冷湖层\nVortex 列块 (轻时序/宽对象) + Apache Iceberg v3 (Variant 自动裂变 + Puffin)"]
        EXT[("企业级外部联邦 (ENT)\nOBDA 存量 RDBMS / 数仓 + 外部时序库 (ClickHouse / GreptimeDB)")]
    end

    GW --> SEC --> OPT
    INGEST --> SEC --> HOT
    OPT <--> META
    GW <--> TSO
    OPT --> EXEC
    EXEC <--> HOT
    EXEC <--> COL
    EXEC <--> EXT
    KBOX --> HOT

    HOT -- "增量事件流" --> IVM
    IVM -- "Inferred 闭包 + _sys_conflicts" --> HOT
    IVM -- "语义快照归档" --> COL
    HOT -- "Variant 自动列裂变归档" --> COL
    META <--> COL
```

---

## 4. 开源生态融合与 Rust Crates 组装矩阵

| 子系统模块 | 借鉴的标杆系统 / 论文 | 核心 Rust Crates / 选型 | OntoBase 自研核心增值点 |
|---|---|---|---|
| **关系与列式执行** | DuckDB / DataFusion / Velox | `arrow-rs`, `datafusion`, `arrow-flight` | 注入 `FreeJoinExec`、度数感知翻转、CSR `PPR/PCST` 算子、ReBAC 溯源裁剪与 OBDA 下推 |
| **统一热存与零盘云存** | SlateDB / Fjall / Lance | `fjall` (OSS), `slatedb` (ENT), `object_store` | 统一 `StorageBackend` Trait、双时态主键布局、不可变 Segment 级 Ordinal 与跨模态 MVCC 位图 |
| **列存与开放湖仓** | Vortex / Iceberg v3 / Nessie | `vortex`, `iceberg-rust`, `parquet` (Variant) | 消除 7 格式碎片；特征集聚簇 + `Variant` 零 DDL 自动列裂变 + 语义快照清单多表协同 |
| **语义与图查询标准** | ISO GQL / SQL:PGQ / Oxigraph | `sqlparser-rs`, 自研 GQL/PGQ 前端, `oxrdf`/`spargebra`(P2) | 将 SQL:PGQ / ISO GQL / MCP 与 SPARQL 1.2 编译至同一套 DataFusion + Free Join 代数引擎 |
| **双层查询优化器** | Cascades / RisingWave / egglog | `egglog` (预算受限 OLAP), 自研 Plan Cache | OLTP 零编译抖动快路径 + OLAP 等价饱和消除 Phase-Ordering，兼顾低延迟与全局最优 |
| **混合增量语义推理** | Feldera (DBSP) / RDFox (FBF) / Scallop | `dbsp` (无环规则) + 自研 `FBF` (带环递归) | 根除带环自支撑幽灵环、内存可控；Viterbi/Top-$k$ WMC 精确溯源、次协调冲突隔离、可逆 `sameAs` |
| **纯 Rust 神经符号检索** | Extended RaBitQ / ACORN / MUVERA | 纯 Rust 自研图索引内核 + `tantivy` + `ort` | 放弃 C++ `usearch` 黑盒；原位织入 ACORN-1 穿透游走、1–9 bit RaBitQ、ColBERT/ColPali MUVERA 与 MRL |
| **AI Agent 记忆与抽取** | HippoRAG 2 / G-Retriever / Graphiti / XGrammar | CSR 原生 PPR & PCST、Schema→CFG 导出器 | `TBox/SHACL` 编译至受限解码语法、双时态情景/语义/程序记忆巩固衰减、Token 预算最优子图 |
| **行动层与控制面** | Palantir / Temporal / Zanzibar | `wasmtime`, `openraft` (ENT), `opentelemetry` | 确定性 Wasm 沙箱 + HITL 审批状态机 + Outbox/Saga 补偿 + Inference-Proof ReBAC 权限图 |

---

## 5. 文档体系导航与 Cargo Workspace 分层规划

### 5.1 `docs/` 核心设计文档索引（v3.0）
- [00-Architecture-Overview.md](./00-Architecture-Overview.md) — 同核双轨战略、v3.0 八大破局、四平面拓扑、Workspace 边界与分阶段/远期路线图
- [01-Ontology-Metamodel-and-Storage.md](./01-Ontology-Metamodel-and-Storage.md) — 六元模型、统一物理编码（`4B` 谓词、保序 `i64/f64`、无可变类 ID）、双时态主键、2 格式收束与不可变段 Ordinal
- [02-Hybrid-Reasoning-and-Provenance.md](./02-Hybrid-Reasoning-and-Provenance.md) — L1 重写 + L2 混合增量（无环 DBSP + 带环 FBF）、代数严密半环（Viterbi + Top-$k$ WMC）、非吸收增量权限与 ReBAC、大簇 `sameAs` 优化
- [03-Vector-and-Neuro-Symbolic-Search.md](./03-Vector-and-Neuro-Symbolic-Search.md) — 纯 Rust 向量内核、`Extended RaBitQ (1–9 bit)`、`ACORN-1`、`MUVERA` 多向量多模态检索、`MRL` 与零停机 Re-embedding
- [04-TimeSeries-and-Temporal-Ontology.md](./04-TimeSeries-and-Temporal-Ontology.md) — 双时态 Agent 记忆模型（Zep/Graphiti 范式）、`Stream-to-State` 迟滞状态桥接器、统一 `Vortex` 轻时序与外部 TSDB 联邦
- [05-Algorithmic-Optimizations-and-Cluster-Ops.md](./05-Algorithmic-Optimizations-and-Cluster-Ops.md) — 双层编译与 SOTA 算法矩阵、超级节点治理、Zero-Disk 集群运维隔离与 Evaluation-First 评测体系
- [06-Ontology-Evolution-Federation-and-Agent-API.md](./06-Ontology-Evolution-Federation-and-Agent-API.md) — AI-Native 写入抽取（XGrammar/Schema Induction）、CSR 原生 PPR/PCST 上下文组装、HITL/Saga 行动层、类 Git 分支与 OBDA 联邦

### 5.2 物理双仓 Cargo Workspace 边界规划（[ADR-001](../adr/ADR-001-Open-Core-Single-Core-Dual-Track.md)）

#### 仓库一：公开开源主仓（`ontobase` · Public · Apache-2.0，Phase 0 全力聚焦）
```text
ontobase/
├── Cargo.toml
├── LICENSE                                # Apache-2.0
├── deny.toml                              # cargo-deny 许可证防火墙（阻断 GPL/AGPL/SSPL 及禁用 crate）
├── AGENTS.md                              # 研发与 AI 编程助手架构红线宪章
├── crates/
│   ├── ontobase-traits/                   # 6 大核心插件 Trait 契约 (Storage/Catalog/Reasoner/Security/Action/Federation)
│   ├── ontobase-id/                       # 64-bit EntityId + 32-bit PredId + 保序 i64/f64 编码 + FSST 词典
│   ├── ontobase-metamodel/                # 六元模型、区间树 + 2-Hop、SHACL 增量校验、XGrammar/JSON Schema 导出器
│   ├── ontobase-segment/                  # 不可变统一段 (mmap CSR + 纯 Rust Extended RaBitQ/ACORN/MUVERA + Tantivy)
│   ├── ontobase-storage-local/            # OSS 本地后端 (Fjall 双时态 KV + L0 Delta Overlay + 本地段/Vortex/Iceberg)
│   ├── ontobase-reasoner/                 # L1 重写 + L2(SCC 分层 DBSP + FBF) + 可逆证明袋/WMC + 次协调冲突隔离
│   ├── ontobase-memory/                   # 双时态 Agent 记忆 (情景/语义/程序) + 衰减巩固 + 嵌入式 Stream-to-State 桥接
│   ├── ontobase-query/                    # 双层编译器 (OLTP 快路径 + 预算受限 egglog)、DataFusion + Free Join + PPR/PCST
│   ├── ontobase-kbox/                     # Wasmtime 确定性沙箱引擎 + 风险分级/污点升级拦截契约
│   ├── ontobase-runtime/                  # OntoBaseBuilder 依赖注入组装层 + PGQ/GQL & Native MCP 服务引擎
│   └── ontobase-cli-sdk/                  # 单二进制 OSS 入口 (`OntoBaseBuilder::oss_default()`) + Python/Rust Embedded SDK
└── benches/                               # Evaluation-First 四维可复现评测套件 (含带环删改压测与 Agent QA)
```

#### 仓库二：独立商业私有仓（`ontobase-enterprise` · Private · Commercial，Phase 1 拉起）
```text
ontobase-enterprise/
├── Cargo.toml                             # 顶层组合 Workspace（引入 vendor/ontobase 或锁定 rev；本地开发用 [patch] 联调）
├── vendor/ontobase/                       # Git Submodule 指向公开开源主仓指定稳定 Commit / Tag
├── crates/
│   ├── enterprise-storage-cloud/          # Zero-Disk SlateDB (S3 LSM) + NVMe 缓存 + Group Commit + 盐化超级节点 + Bulk SST
│   ├── enterprise-control-raft/           # OpenRaft 控制面、Per-Tenant TBox、Git 多分支 DIFF、蓝绿 SchemaEpoch 切换
│   ├── enterprise-ivm-cluster/            # 分布式弹性 IVM 推理池、影子追平流水线、Schema Induction 自动分支提议
│   ├── enterprise-security-rebac/         # Inference-Proof ReBAC (Zanzibar 融合)、BYOK KMS、不可篡改审计链
│   ├── enterprise-kbox/                   # HITL 人工审批状态机、Outbox/Saga 外部动作补偿、A2A 事件订阅总线
│   └── enterprise-federation/             # OBDA 存量库零搬迁联邦、Kafka/MQTT 分布式桥接、ClickHouse/GreptimeDB 下推
├── bin/ontobase-enterprise/               # ~50 行组装入口：向 OntoBaseBuilder 注入 6 个商业 Trait，零代码分叉
└── deploy/k8s-operator/                   # 云原生四平面弹性编排、Serverless Scale-to-Zero 与混沌自愈控制器
```

---

## 6. 分阶段演进里程碑与远期可选自研规划

### 6.1 三阶段务实交付路线图
- **Phase 0：开源单机极速内核（0–4 个月）**
  - 交付 `ontobase` 单二进制 + Python Embedded SDK（`pip install ontobase`）；
  - 跑通双时态 KV + 不可变段（CSR + 纯 Rust Extended RaBitQ/ACORN）+ L1/L2(DBSP+FBF) 正确版推理 + SHACL 校验 + SQL:PGQ/GQL 核心子集 + Native MCP（含 PPR/PCST）+ 公开可复现 Benchmark。
- **Phase 1：AI-Native 闭环与开放湖仓（4–9 个月）**
  - 开源补全：XGrammar/LLGuidance 受限解码抽取、MUVERA 多向量（ColBERT/ColPali）、Zep/Graphiti 双时态 Agent 记忆巩固衰减、嵌入式 `Stream-to-State`、`Vortex` + `Iceberg v3 Variant` 本地归档；
  - 商业首发（Enterprise Beta）：`OpenRaft` 控制面 + `SlateDB` Zero-Disk 云存储 + 类 Git 多分支 `DIFF ENTAILMENT` + 蓝绿切换 + HITL/Saga 行动层。
- **Phase 2：企业级分布式治理与生态完备（9–18 个月）**
  - 商业 GA：Per-Tenant TBox + Inference-Proof ReBAC + BYOK + Embedding 零停机灰度 Re-embedding + OBDA 存量联邦 + 分布式 Kafka/外部 TSDB 桥接 + 百亿 Bulk SST 灌库；
  - 生态补全：SPARQL 1.2 / RDF-star 合规适配层、K8s Operator Serverless 弹性调度。

### 6.2 远期可选自研规划（Long-Term Optional Roadmap — 视业务规模未来决策）
以下模块在 v3.0 阶段**刻意不投入重资产自研**，作为架构预留位记录，待真实生产负载触发明确阈值后再行评估：
1. **本地 NVMe Shared-Nothing Multi-Raft + Percolator 2PC 引擎**：仅当出现超高频、亚毫秒级跨分片强一致 OLTP 写入客户（Zero-Disk S3 写入延迟无法满足，即使借助 S3 Express One Zone 仍成瓶颈）时，再通过 `StorageBackend` Trait 扩展自研。
2. **全功能自研列式时序数据库内核（原 `ontobase-ts` 独立引擎）**：仅当外部时序库联邦（ClickHouse / GreptimeDB）无法满足超紧密图-时序联合事务需求时，再评估基于 `Vortex` 深度扩展独立时序存储引擎。
3. **嵌套时间戳流式引擎（DBSP Nested Streams / FlowLog 模式）**：作为商业版推理集群的备选引擎，供「超大内存 + 极高频带环边删改」的极端金融风控场景按规则开启。
4. **实验性与次要扩展**：`BoxEmbedding` 几何包含嵌入（待工业界大规模验证 ROI 后评估）、`PGM-Index` 学习型块内索引（当 SST 块索引内存占比实测 $>15\%$ 时再引入）、`GraphQL` 独立协议网关（优先由社区或外部薄代理层承接）。
