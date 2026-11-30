# OntoBase 开源核心总体架构与设计哲学

**版本**：v3.0（Apache-2.0 开源核心架构版：插件化可扩展内核、AI-Native 读写闭环、数学严密混合推理与双格式极简存储）  
**开发语言**：Rust（Edition 2024，零 GC 停顿、内存安全、SIMD / 异步 IO 原生）  
**目标定位**：面向 AI Agent 时代与高合规决策场景的**神经符号本体数据库核心引擎（Grounded Context, Reasoning & Action Infra）**

---

## 1. 架构定位：稳定单一核心 + 可插拔扩展边界

`OntoBase Core` 坚持 **「单一稳定核心 + 插件化扩展边界（Single Core, Pluggable Plane）」** 原则：

1. **零依赖开箱即用（Apache-2.0）**：
   - 形态：单二进制服务 + **进程内嵌入式 SDK（Rust / Python）**，零外部依赖，5 分钟跑通本体建模、混合推理、多模态过滤向量、GraphRAG 检索与 Native MCP 工具链；
   - 能力：完整包含本体六元模型、双时态热存、不可变统一段、L1 重写 + L2 混合增量推理（DBSP + FBF）、SHACL 校验、次协调冲突隔离、HippoRAG 2 (PPR) / G-Retriever (PCST) 子图组装、XGrammar 受限解码模式导出、双时态 Agent 记忆与同步 Wasmtime Action 沙箱。
2. **通过 6 大稳定 Trait 解耦扩展**：
   - 所有核心引擎逻辑沉淀于 `crates/ontobase-*`；
   - 持久化存储、目录控制面、推理调度、安全评估、行动运行时与外部数据源适配均通过 `crates/ontobase-traits` 定义的 6 大插件 Trait 抽象，并由 `crates/ontobase-runtime::OntoBaseBuilder` 统一注入装配；
   - 任何外部应用、云托管发行版或企业版扩展均可零分叉替换上述插件实现，100% 复用网关、查询、推理、不可变段格式与 MCP 协议。

---

## 2. 核心工程破局（v3.0）

| 关键挑战 | 传统方案痛点 | OntoBase Core v3.0 核心解法 |
|---|---|---|
| **1. 数据开放 vs 语义开放** | 外部引擎直读开放表格式时丢失本体层次与推导语义 | **统一语义快照清单 + 双轨暴露**：在线走 SQL:PGQ / GQL / MCP 网关重写；归档侧绑定 `SchemaEpoch` 与 `Stated`/`Inferred`/`Variant` 快照视图，实现数据与语义同步开放 |
| **2. 存储格式爆炸 vs 动态对象性能** | 多模库维护多套私有格式导致 MVCC/GC 失控；宽表稀疏 NULL 或整文档写放大 | **2 套物理格式极简收束**：热层「双时态细粒度 KV + 内容寻址不可变统一段（CSR/向量/全文共置，段级 `LocalOrdinal`）」；列存层「Rust 原生 `Vortex` + `Iceberg v3 Variant` 自动列裂变」 |
| **3. 带环递归闭包删除回缩** | 单层整数计数在带环图上产生「自支撑幽灵环」；嵌套流 Trace 内存膨胀 $5\times \sim 10\times$ | **L1 + L2(Tarjan SCC 分层：无环 DBSP + 带环 FBF) 混合引擎**：无环规则走 DBSP Z-set；带环递归采用 **RDFox 风格无 Trace FBF 算法**，低内存且数学严密 |
| **4. 置信度虚高与推理越权侧信道** | Noisy-OR 违背半环分配律导致重复计分；吸收律直接进增量态破坏减法可逆；32-bit 密级掩码过窄 | **代数严密半环 + 可逆计数证明袋**：物化层采用 Viterbi/Gödel/Tropical 严格半环，精算层按需 **Top-$k$ Proofs + WMC**；增量态保留非吸收计数，吸收律仅在读视图化简；权限采用可变长 `PolicyTagSet` + 可插拔 `SecurityEvaluator` |
| **5. AI 写入冷启动与上下文幻觉** | 本体人工维护成本高；外挂向量库事务失步、高过滤召回坍塌；k-hop 撑爆 Token 预算 | **AI-Native 读写双闭环**：写侧 `TBox/SHACL → XGrammar/LLGuidance` 受限解码 + 双时态 Agent 记忆；读侧纯 Rust **Extended RaBitQ + ACORN-1 + MUVERA** + CSR 原生 **HippoRAG 2 (PPR) & G-Retriever (PCST)** |
| **6. 高频时序风暴 vs 造轮子陷阱** | 遥测直接写三元组触发推理雪崩；自研全功能 TSDB 研发黑洞 | **聚焦差异化 `Stream-to-State` 桥接器**：迟滞去抖算子过滤 $>99.9\%$ 噪声，仅发射离散语义状态区间进 ABox；轻度时序复用统一 `Vortex` 列块，海量时序通过 `FederationProvider` 对接外部时序数据源 |
| **7. 行动层安全与间接提示词注入** | 缺乏前置校验、What-If 沙盘与来源污点防线，恶意外部文本可诱骗 Agent 误写核心库 | **分级风险 `KBox` + 污点强制升级**：内置 SHACL 校验、L3 What-If 推演与确定性 `Wasmtime` 沙箱；凡沾染 `ExternalUntrusted` 污点的自动写动作强制升级为人工审批 |

---

## 3. 核心四平面逻辑架构

```mermaid
flowchart TB
    subgraph AccessPlane["接入与 AI-Native 协议平面"]
        GW["统一查询与协议网关\nSQL:2023 PGQ / ISO GQL | Arrow Flight SQL | Native MCP | SPARQL 1.2 (Phase 2)"]
        INGEST["AI-Native 写入管线\nTBox/SHACL -> XGrammar/LLGuidance 受限解码 | 实体消歧 | 嵌入式 Stream-to-State"]
        SEC["安全评估边界 (SecurityEvaluator Trait)\nNamespace + 可变长 PolicyTagSet + Inference-Proof 证明链校验 + 污点升级门禁"]
    end

    subgraph ControlPlane["元数据与版本控制平面 (CatalogControlPlane Trait)"]
        META["语义目录与版本清单\n默认: 本地原子 WAL Manifest (SchemaEpoch / SnapshotEpoch / 本地分支快照)\n可扩展: 通过 Trait 替换自定义分布式目录"]
    end

    subgraph ComputePlane["混合计算、推理与行动平面"]
        OPT["双层查询编译器\nOLTP 快路径 (Plan Cache + OWL 2 QL 重写) | OLAP 预算受限 egglog + Wander Join"]
        EXEC["DataFusion 向量化混合执行器\nFree Join | CSR 原生 PPR / PCST | 超级节点双向翻转 | 溯源权限裁剪"]
        IVM["L2 混合增量推理引擎 (ReasoningScheduler Trait)\nTarjan SCC 分层 (无环 DBSP + 带环 FBF) | 次协调冲突隔离 | 可逆证明袋 / Top-k WMC"]
        KBOX["KBox 行动运行时 (ActionRuntime Trait)\n默认: Wasmtime 确定性沙箱 | 可扩展: 异步审批与外部动作编排"]
    end

    subgraph StoragePlane["双格式收束存储平面 (StorageBackend & FederationProvider Traits)"]
        HOT["热事务与不可变统一段\n默认: Fjall 双时态 KV + L0 Delta Overlay + 本地内容寻址 .oseg 段\n[段内共置: 双向 mmap CSR + 纯 Rust Extended RaBitQ/ACORN/MUVERA + Tantivy]"]
        COL["统一列存与开放格式层\nRust 原生 Vortex 列块 (轻时序/宽对象) + Apache Iceberg v3 (Variant 自动裂变 + Puffin)"]
        EXT[("外部数据源适配 (FederationProvider Trait)\n通过轻量 TableHandle 与查询层解耦扩展")]
    end

    GW --> SEC --> OPT
    INGEST --> SEC --> HOT
    OPT <--> META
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

## 4. 开源生态与核心 Crates 选型矩阵

| 子系统模块 | 核心理论 / 标杆借鉴 | 核心 Rust 选型 | OntoBase 自研核心增值点 |
|---|---|---|---|
| **关系与列式执行** | DuckDB / DataFusion | `arrow-rs`, `datafusion`, `arrow-flight` | 注入 `FreeJoinExec`、度数感知翻转、CSR `PPR/PCST` 算子与溯源权限裁剪 |
| **热存与不可变段** | Fjall / Lance | `fjall`, `memmap2`, `roaring` | 统一 `StorageBackend` Trait、双时态主键布局、内容寻址 `.oseg` 段级 `LocalOrdinal` 与 `L0 Delta Overlay` |
| **列存与开放表格式** | Vortex / Iceberg v3 | `vortex`, `iceberg-rust`, `parquet` (Variant) | 2 套物理格式收束；特征集聚簇 + `Variant` 零 DDL 自动列裂变 + 语义快照清单 |
| **语义与图查询标准** | ISO GQL / SQL:PGQ / Oxigraph | `sqlparser-rs`, 自研 GQL/PGQ 前端, `oxrdf`/`spargebra`(P2) | 将 SQL:PGQ / ISO GQL / MCP 与 SPARQL 1.2 编译至同一套 DataFusion + Free Join 代数引擎 |
| **双层查询优化器** | Cascades / egglog | `egglog` (预算受限 OLAP), 自研 Plan Cache | OLTP 亚毫秒快路径 + OLAP 预算受限等价饱和消除 Phase-Ordering |
| **混合增量语义推理** | Feldera (DBSP) / RDFox (FBF) / Scallop | 自研 DBSP 语义增量电路（无环）+ 自研 FBF（带环） | Tarjan SCC 分层调度、彻底消除带环幽灵环、可逆证明袋与 Top-$k$ WMC 精确溯源 |
| **纯 Rust 神经符号检索** | Extended RaBitQ / ACORN / MUVERA | 纯 Rust 自研图索引内核 + `tantivy` + `ort` | 原位织入 ACORN-1 穿透游走、1–9 bit RaBitQ、ColBERT/ColPali MUVERA 与 MRL |
| **AI Agent 记忆与抽取** | HippoRAG 2 / G-Retriever / Graphiti / XGrammar | CSR 原生 PPR & PCST、Schema→EBNF 导出器 | `TBox/SHACL` 编译至受限解码语法、双时态三层记忆巩固衰减、Token 预算最优子图 |
| **行动沙箱与可观测** | Wasmtime / OpenTelemetry | `wasmtime`, `opentelemetry`, `prometheus` | 确定性 Wasm 沙箱、不可绕过的污点升级安全门禁与语义级可观测指标 |

---

## 5. 文档导航与 Cargo Workspace 结构

### 5.1 核心设计文档索引
- [00-Architecture-Overview.md](./00-Architecture-Overview.md) — 总体架构、核心破局、四平面拓扑与 Workspace 结构
- [01-Ontology-Metamodel-and-Storage.md](./01-Ontology-Metamodel-and-Storage.md) — 本体六元模型、零矛盾物理编码、双时态主键与双格式收束存储
- [02-Hybrid-Reasoning-and-Provenance.md](./02-Hybrid-Reasoning-and-Provenance.md) — SCC 分层 DBSP+FBF 增量推理、严格半环、可逆证明袋与安全裁剪
- [03-Vector-and-Neuro-Symbolic-Search.md](./03-Vector-and-Neuro-Symbolic-Search.md) — 纯 Rust 向量内核、Extended RaBitQ、ACORN-1、MUVERA 与 MRL
- [04-TimeSeries-and-Temporal-Ontology.md](./04-TimeSeries-and-Temporal-Ontology.md) — 双时态 Agent 记忆模型、`Stream-to-State` 迟滞桥接与统一 `Vortex` 列存
- [05-Algorithmic-Optimizations-and-Cluster-Ops.md](./05-Algorithmic-Optimizations-and-Cluster-Ops.md) — 双层编译、算法矩阵、超级节点治理与 Evaluation-First 评测体系
- [06-Ontology-Evolution-Federation-and-Agent-API.md](./06-Ontology-Evolution-Federation-and-Agent-API.md) — AI-Native 读写闭环、PPR/PCST、分级行动沙箱、污点防护与协议契约

### 5.2 Cargo Workspace 结构（Apache-2.0）
```text
ontobase/
├── Cargo.toml
├── LICENSE                                # Apache-2.0
├── deny.toml                              # cargo-deny 许可证防火墙
├── AGENTS.md                              # 研发与 AI 编程助手架构红线宪章
├── crates/
│   ├── ontobase-traits/                   # 6 大核心插件 Trait 契约 (Storage/Catalog/Reasoner/Security/Action/Federation)
│   ├── ontobase-id/                       # 64-bit EntityId + 32-bit PredId + 保序 i64/f64/Decimal128/0x20 短串 + FSST
│   ├── ontobase-metamodel/                # 六元模型、SCC 缩点 Tree-Cover + 2-Hop、SHACL 增量校验、XGrammar/JSON Schema 导出
│   ├── ontobase-segment/                  # 内容寻址不可变统一段 (双向 mmap CSR + 纯 Rust Extended RaBitQ/ACORN/MUVERA + Tantivy)
│   ├── ontobase-storage-local/            # 本地存储默认实现 (Fjall 双时态 KV + L0 Delta Overlay + 本地段文件/Vortex/Iceberg)
│   ├── ontobase-reasoner/                 # L1 重写 + L2(SCC 分层 DBSP + FBF) + 可逆证明袋/WMC + 次协调冲突隔离
│   ├── ontobase-memory/                   # 双时态 Agent 记忆 (情景/语义/程序) + 衰减巩固 + 嵌入式 Stream-to-State 桥接
│   ├── ontobase-query/                    # 双层编译器 (OLTP 快路径 + 预算受限 egglog)、DataFusion + Free Join + PPR/PCST
│   ├── ontobase-kbox/                     # Wasmtime 确定性沙箱引擎 + 风险分级/污点升级拦截契约
│   ├── ontobase-runtime/                  # OntoBaseBuilder 依赖注入组装层 + 安全门禁 + PGQ/GQL & Native MCP 服务引擎
│   └── ontobase-cli-sdk/                  # 单二进制入口 + Python/Rust Embedded SDK
└── benches/                               # Evaluation-First 四维可复现评测套件 (含带环删改压测与 Agent QA)
```

---

## 6. 开源核心演进路线与远期边界

- **Phase 0（0–4 个月）**：单机极速内核 MVP（单二进制 + Python/Rust 嵌入式 SDK、双时态存储、元模型与 SHACL、不可变段 + 纯 Rust 过滤向量、SCC 分层 DBSP+FBF 推理、SQL:PGQ/GQL 核心子集、Native MCP + PPR/PCST、公开四维 Benchmark）。
- **Phase 1（4–9 个月）**：AI-Native 读写全闭环深化（XGrammar 受限解码管线、MUVERA 多模态文档检索、Zep/Graphiti 双时态 Agent 记忆巩固与衰减、嵌入式 `Stream-to-State`、`Vortex` + `Iceberg v3 Variant` 归档协同）。
- **Phase 2（9–18 个月）**：生态与标准扩展（SPARQL 1.2 / RDF-star 合规适配层、社区连接器与可插拔扩展生态）。
- **远期可选评估清单**：详见 [LONG-TERM-OPTIONAL-ROADMAP.md](../roadmap/LONG-TERM-OPTIONAL-ROADMAP.md)。
