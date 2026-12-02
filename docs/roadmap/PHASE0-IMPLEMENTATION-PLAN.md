# Phase 0 实施计划（0–4 个月：开源单机极速内核 MVP）

**里程碑目标**：发布可编译、零外部依赖、可 5 分钟上手的 **OntoBase v0.1 OSS Core**（单二进制服务 + Rust/Python 嵌入式 SDK `pip install ontobase`），跑通 **双时态存储 + 数学严密混合推理 + 纯 Rust 过滤向量 + CSR 原生 PPR/PCST + Native MCP** 全链路，并同步公开四维可复现评测套件。

**当前交付状态**：Sprint 1–8 已完成，v0.1 Release Candidate 提交终审。安装候选制品、复测命令及适用范围见 [Quickstart](../../quickstart/README.md) 与[公开评测报告](../validation/sprint8/week16/README.md)。

---

## 1. Crate 依赖拓扑（严禁循环依赖与反向依赖）

```mermaid
flowchart BT
    ID["ontobase-id\n(EntityId/PredId/保序标量/FSST)"]
    TRAITS["ontobase-traits\n(6 大核心插件 Trait 契约)"]
    META["ontobase-metamodel\n(六元模型/区间树+2-Hop/SHACL/XGrammar导出)"]
    SEG["ontobase-segment\n(不可变统一段: CSR + 纯 Rust RaBitQ/ACORN + Tantivy)"]
    LOCAL["ontobase-storage-local\n(Fjall 双时态 KV + L0 Delta Overlay + 本地段/Vortex)"]
    REAS["ontobase-reasoner\n(L1 重写 + SCC 分层 DBSP/FBF + 可逆证明袋 + 冲突隔离)"]
    MEM["ontobase-memory\n(双时态 Agent 记忆 + 衰减巩固 + 嵌入式 Stream-to-State)"]
    QUERY["ontobase-query\n(双层编译器 + DataFusion + Free Join + PPR/PCST)"]
    KBOX["ontobase-kbox\n(Wasmtime 沙箱 + 风险分级 + 污点升级拦截)"]
    RUNTIME["ontobase-runtime\n(OntoBaseBuilder 依赖注入组装 + PGQ/GQL/MCP 服务核心)"]
    SDK["ontobase-cli-sdk\n(单二进制 OSS 入口 + Python PyO3 嵌入式绑定)"]

    TRAITS --> ID
    META --> ID
    META --> TRAITS
    SEG --> ID
    SEG --> TRAITS
    LOCAL --> TRAITS
    LOCAL --> SEG
    REAS --> META
    REAS --> TRAITS
    MEM --> META
    MEM --> TRAITS
    QUERY --> META
    QUERY --> REAS
    QUERY --> SEG
    QUERY --> TRAITS
    KBOX --> META
    KBOX --> QUERY
    KBOX --> TRAITS
    RUNTIME --> QUERY
    RUNTIME --> MEM
    RUNTIME --> KBOX
    RUNTIME --> TRAITS
    SDK --> LOCAL
    SDK --> RUNTIME
```

---

## 2. `ontobase-traits` 6 大核心 Trait 与 `OntoBaseBuilder` 契约草案（Sprint 1 冻结）

为保证核心引擎与各类部署形态、插件后端 100% 同核解耦且零分叉，Sprint 1 必须优先冻结以下 6 大 Trait 与 `OntoBaseBuilder` 组装器骨架：

```rust
/// 1. 持久化后端契约（默认内置本地 Fjall + 不可变段文件后端，可替换为自定义分布式后端）
#[async_trait]
pub trait StorageBackend: Send + Sync {
    async fn apply_batch(&self, batch: WriteBatch, opts: WriteOptions) -> Result<CommitEpoch>;
    async fn scan_spo(&self, range: SpoRange, snapshot: SnapshotView) -> Result<FactStream>;
    async fn open_segment(&self, seg_id: SegmentId) -> Result<Arc<UnifiedSegment>>;
    async fn l0_delta_overlay(&self, snapshot: SnapshotView) -> Result<Arc<DeltaAdjacencyView>>;
}

/// 2. 元数据与版本控制面契约（默认内置本地原子 WAL Manifest，可替换为自定义分布式目录）
#[async_trait]
pub trait CatalogControlPlane: Send + Sync {
    fn current_tbox(&self, tenant: TenantId, branch: &BranchName) -> Result<Arc<ImmutableTBox>>;
    async fn commit_manifest(&self, delta: ManifestDelta) -> Result<SemanticSnapshot>;
    async fn create_branch(&self, from: &BranchName, name: &BranchName) -> Result<BranchMeta>;
}

/// 3. 增量推理调度契约（默认内置进程内异步推理池，可替换为独立弹性调度器）
#[async_trait]
pub trait ReasoningScheduler: Send + Sync {
    async fn submit_delta(&self, epoch: CommitEpoch, delta: FactDeltaBatch) -> Result<()>;
    async fn wait_entailed(&self, target_epoch: CommitEpoch, timeout: Duration) -> Result<CommitEpoch>;
    async fn explain_fact(&self, fact_id: FactId, exact_wmc: bool) -> Result<DerivationProofDag>;
}

/// 4. 安全与权限评估契约（默认内置 Namespace + 可变长 PolicyTagSet，支持自定义细粒度策略）
#[async_trait]
pub trait SecurityEvaluator: Send + Sync {
    async fn filter_facts(&self, ctx: &AuthContext, candidates: &[FactHandle]) -> Result<RoaringBitmap>;
    async fn allowed_ordinals(&self, ctx: &AuthContext, seg_id: SegmentId) -> Result<RoaringBitmap>;
    fn evaluate_action_escalation(&self, action: &ActionSpec, taint: TrustTier) -> ActionGateDecision;
}

/// 5. 行动运行时契约（默认内置同步 Wasmtime 沙箱，支持扩展异步审批与外部动作编排）
#[async_trait]
pub trait ActionRuntime: Send + Sync {
    async fn invoke(&self, req: ActionInvocation, ctx: &AuthContext) -> Result<ActionOutcome>;
}

/// 6. 外部联邦契约（默认内置本地文件/开放表格式读写，支持扩展外部异构数据源连接器）
#[async_trait]
pub trait FederationProvider: Send + Sync {
    async fn resolve_table_provider(&self, mapping: &VirtualMappingId) -> Result<TableHandle>;
}

/// 统一依赖注入组装器（位于 ontobase-runtime）：
/// - 单二进制/嵌入式默认通过标准 OSS 后端组装
/// - 下游扩展仅替换注入 6 个 Trait 实现，零复制复用 100% 网关/查询/推理/MCP 代码
pub struct OntoBaseBuilder {
    pub storage: Arc<dyn StorageBackend>,
    pub catalog: Arc<dyn CatalogControlPlane>,
    pub reasoner: Arc<dyn ReasoningScheduler>,
    pub security: Arc<dyn SecurityEvaluator>,
    pub action_runtime: Arc<dyn ActionRuntime>,
    pub federation: Arc<dyn FederationProvider>,
}
```

Sprint 1 冻结的标量编码及联邦句柄见 [ADR-006](../adr/ADR-006-Sprint1-Encoding-and-Federation-Contract.md)。快照、幂等键与异步联邦契约见 [ADR-007](../adr/ADR-007-Snapshot-Action-and-Federation-Contracts.md)。DataFusion 适配在 Sprint 7 的查询层实现。

| 已交付 Sprint | 架构决策 | 实测记录 |
|---|---|---|
| 2 | [ADR-008 · 本地双时态存储](../adr/ADR-008-Local-Bitemporal-Storage.md) | 工作区双时态、WAL 和恢复测试 |
| 3 | [ADR-009 · 不可变段与元模型](../adr/ADR-009-Immutable-Segments-And-Metamodel.md) | 工作区 OSEG、跨段 CSR 和 SHACL 测试 |
| 4 | [ADR-010 · 压实与跨模态快照](../adr/ADR-010-Compaction-And-Multimodal-Snapshots.md) | [百万向量召回](../validation/sprint4/vector-release.txt) · [跨模态并发](../validation/sprint4/multimodal-release.txt) |
| 5 | [ADR-011 · 源提交上的双时态增量推理](../adr/ADR-011-Reasoning-Sessions-and-Temporal-Publication.md) | [十万步对拍](../validation/sprint5/differential-release.txt) · [峰值工作集](../validation/sprint5/differential-rss.txt) |
| 6 | [ADR-012 · 可逆证明与授权解释](../adr/ADR-012-Counted-Provenance-and-Authorized-Explanation.md) · [ADR-013 · 冲突、实体等价与假说沙盘](../adr/ADR-013-Conflicts-Equivalence-and-What-If.md) | [第 11 周十万步溯源对拍](../validation/sprint6/week11/provenance-release.txt) · [第 11 周门禁](../validation/sprint6/week11/gates.txt) · [第 12 周 Release 验收](../validation/sprint6/week12/acceptance-release.txt) · [第 12 周门禁](../validation/sprint6/week12/gates.txt) |
| 7 | [ADR-014 · 快照查询与执行](../adr/ADR-014-Query-Snapshots-and-Execution.md) · [ADR-015 · 检索与行动沙箱](../adr/ADR-015-Retrieval-and-Action-Sandbox.md) | [第 13 周计划缓存、超级节点与历史授权](../validation/sprint7/week13/) · [第 14 周检索、沙箱、双后端与五项门禁](../validation/sprint7/week14/) |
| 8 | [ADR-016 · 图查询、MCP 与 Python 嵌入接口](../adr/ADR-016-Protocol-and-Embedded-SDK.md) | [第 15 周双平台 ABI3、CLI 与六插件协议验收](../validation/sprint8/week15/README.md) · [第 16 周四维评测、Quickstart 与六项门禁](../validation/sprint8/week16/README.md) · [RC 制品清单](../../release/v0.1/manifest.json) |

---

## 3. 逐 Sprint 工程拆解（8 个双周 Sprint = 16 周）

### Sprint 1–2（第 1–4 周）：底座编码、Trait 契约与双时态热存
- **交付物**：
  - 初始化公开主仓 Cargo Workspace、CI 流水线（`fmt` / `clippy -D warnings` / **`cargo deny check`** / DCO 检查 / `proptest`）；
  - 完成 `ontobase-id`（64-bit `EntityId`、`32-bit PredId`、保序 `i64`/`f64`/`TimestampNs`/`Decimal128`、固定 8B `0x20` 短串、`BLAKE3-128` + `FSST` 词典）；
  - 冻结 `ontobase-traits` 6 大核心接口与 `ontobase-runtime::OntoBaseBuilder` 组装骨架；
  - 完成 `ontobase-storage-local`（`Fjall` 双时态主键 `CF_SPO/POS/OSP` + `PropsRef` 符号槽 + 本地 WAL Manifest + `L0 Delta Adjacency Overlay`）。
- **门禁验收**：`proptest` 100 万次随机键值序校验 100% 通过；`cargo deny check` 零告警；同 `(S,P,O)` 多段有效时间区间读写与 `AS OF VALID TIME` 回溯零覆盖错误。

### Sprint 3–4（第 5–8 周）：元模型、不可变统一段与纯 Rust 过滤向量
- **交付物**：
  - 完成 `ontobase-metamodel`（六元模型、Tree-Cover Interval + 2-Hop 编码、SHACL 局部邻域增量校验器、XGrammar/JSON Schema 导出器初版）；
  - 完成 `ontobase-segment`（内容寻址不可变段、段级 `LocalOrdinal`、`SegmentAliveBitmap` MVCC 掩码、支持跨段标志位的 `mmap CSR` + Leveled Compaction $K \le 8$）；
  - 实现**纯 Rust 向量索引核心**：`Extended RaBitQ (1–4 bit)` SIMD 核 + 原生 `ACORN-1` 二跳穿透游走 + `Tantivy` 稀疏/BM25 混合段。
- **门禁验收**：100 万条 1024d 向量在过滤选择率 $\sigma = 1\%, 5\%, 25\%$ 下 `Recall@10 >= 0.98`；并发增删 10 万次测试中跨模态幽灵节点数为 `0`。

### Sprint 5–6（第 9–12 周）：SCC 分层混合推理引擎与代数严密溯源
- **交付物**：
  - 完成 `ontobase-reasoner`：
    - `L1`：OWL 2 QL 内存位图零物化重写；
    - `L2`：Tarjan SCC 缩点调度器 + 无环 `DBSP` Z-set 电路 + 带环 **RDFox 风格 FBF** 增量引擎；
    - 统一**可逆计数证明袋**（支持 Viterbi/Gödel/Tropical 严格半环 + 非吸收权限增量维护 + 读视图延迟吸收化简）；
    - 次协调冲突隔离（`_sys_conflicts`）、三级预算熔断与大/小等价簇自适应 `owl:sameAs`；
    - `L3`：`Magic Sets` + `OverlayDelta` 假说沙盘。
- **门禁验收**：**高环密度随机删改 Property Test**（10 万次随机插删带环图与股权交叉环）每步增量结果与全量从零重算结果 **100% 集合一致**；权限删除与置信度删除 100% 可逆无残留。

### Sprint 7–8（第 13–16 周）：查询执行、CSR 原生 PPR/PCST、MCP、SDK 与公开评测
- **交付物**：
  - 完成 `ontobase-query`（OLTP 快路径 Plan Cache + 预算受限 `egglog` + DataFusion `FreeJoinExec` + 度数感知超级节点翻转 + CSR 原生 **HippoRAG 2 PPR** & **G-Retriever PCST** 算子）；
  - 完成 `ontobase-kbox`（同步 `Wasmtime` 沙箱 + 风险分级拦截 + `TrustTier` 污点升级钩子）；
  - 完成 `ontobase-cli-sdk`（单二进制 Server：SQL:2023 PGQ / ISO GQL 核心子集 + **Native MCP Server 四原语** + Python `PyO3` 嵌入式包）；
  - 交付 `benches/run.py` 四维可复现评测套件：带环删改与可逆溯源、过滤 ANN、同预算多跳/时态 QA、WAL 崩溃恢复与跨模态 MVCC。具体语料、比较对象和可选生成模型以第 16 周报告为准。
- **Phase 0 最终 DoD（Definition of Done）**：
  - 全仓库一行命令 `cargo deny check && cargo build --release && cargo test --workspace` 零警告通过；
  - `OntoBaseBuilder` 完整解耦，验证可通过 Mock Trait 替换 6 大扩展后端；
  - 5 分钟 Quickstart 跑通「Python 嵌入建本体 → SHACL 校验写入 → 带环推理与溯源 → MCP 接入 Agent（PPR+PCST 控 Token 预算）→ What-If 沙盘与 Wasm Action」端到端演示；
  - 公开首份诚实、附带一键复跑脚本与硬件口径的 v0.1 Benchmark 报告。
