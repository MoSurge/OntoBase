# AGENTS.md — OntoBase 研发与 AI 编程助手工程总规约

本文件是 **OntoBase v3.0 开源核心主仓库（`ontobase` · Apache-2.0）** 的最高优先级工程宪章。所有人类工程师与 AI Coding Agents（Antigravity / Claude Code / Codex / Cursor 等）在本仓库编写、评审或重构任何代码前，必须严格遵守以下不可突破的架构红线与质量门禁。

---

## 1. 架构铁律（Architecture Invariants — 严禁违背）

### 1.1 物理双仓边界与 `OntoBaseBuilder` 依赖注入铁律（[ADR-001](./docs/adr/ADR-001-Open-Core-Single-Core-Dual-Track.md)）
- **100% 开源洁净度**：本仓库仅存放 Apache-2.0 开源核心代码（扁平化组织于 `crates/ontobase-*`），**严禁引入任何闭源商业逻辑、商业 License 校验或缺失私有 crate 的条件编译占位**，确保任意外部开发者 `cargo build --workspace` 开箱编译通过。
- **插件化与 `OntoBaseBuilder` 组装铁律**：
  - 持久化后端、元数据控制面、推理调度、安全评估、行动运行时与外部联邦必须严格通过 `crates/ontobase-traits` 的 6 大 Trait 注入；
  - `crates/ontobase-runtime` 必须暴露统一的 `OntoBaseBuilder` 依赖注入接口，**严禁在网关、查询、推理或 MCP 层硬编码 `Fjall` 或本地文件系统假设**——确保下游私有商业仓（`ontobase-enterprise`）仅通过替换注入 6 个 Trait 实现即可复用 100% 引擎代码、零分叉。
- **许可证防火墙**：严禁引入任何 `GPL` / `AGPL` / `LGPL` / `SSPL` / `BUSL` 传染性依赖，所有新增依赖必须通过 [`deny.toml`](./deny.toml)（`cargo deny check`）自动校验。

### 1.2 物理编码与存储红线（[ADR-002](./docs/adr/ADR-002-Two-Format-Storage-And-Zero-Disk-Cloud.md)）
1. **位宽严格统一**：
   - `EntityId` / `ConceptId` / `FactId` = 固定 `64-bit` Big-Endian (`u64`)；
   - `PredId` = 全系统统一 **`32-bit` (`u32`, 4 Bytes)**，严禁在任何地方出现 8 字节谓词 ID；
   - 实体 ID 中间 16-bit **仅允许编码不可变的租户 / 分片 / `@colocateVia` 聚合根路由前缀**，**绝对禁止将可变的 Ontology Class 编入实体主键**。
2. **保序编码铁律**：
   - `i64` / `f64` / `TimestampNs` / `Decimal128` 必须采用字节保序定长编码（`0x10..0x13`），**严禁把数值塞进 `BLAKE3` 外部词典**；
   - 短字符串内联（`0x20`）必须采用单一 Tag + 7 字节右补 `0x00` 固定 8B 编码，**严禁把字符串长度编进 Tag 位**（否则破坏 UTF-8 字典序）。
3. **双时态主键铁律**：
   - `CF_SPO` / `CF_POS` / `CF_OSP` 主键必须包含 `~ValidStart(8B)` 且排在 `~CommitEpoch(8B)` 之前，防止同 `(S, P, O)` 的多段历史有效区间互相覆盖。
4. **格式收敛与跨段可见性**：
   - 严禁引入超过 2 套核心物理格式（格式一：热 KV + 不可变统一段；格式二：`Vortex` + `Iceberg v3`）；
   - `LocalOrdinal (u32)` 仅绑定到**不可变 Segment**，严禁绑定到可变分片；
   - 图遍历（`Free Join` / `PPR` / `PCST`）必须同时合并不可变段 CSR 与内存无锁 **`L0 Delta Adjacency Overlay`**，严禁忽略未 Flush 的热写边。

### 1.3 数学与推理红线（[ADR-003](./docs/adr/ADR-003-Hybrid-Incremental-Reasoning-DBSP-FBF.md)）
1. **严禁对带环递归规则使用单层 Z-set 整数计数**：必须通过 Tarjan SCC 缩点分层，仅平凡（无环）SCC 走 `DBSP` Z-set，非平凡（带环）SCC 走 **FBF（Forward/Backward/Forward）**，微批内严格按缩点拓扑序推进。
2. **严禁使用 Noisy-OR 作为半环**：物化层仅允许严格满足分配律的交换半环（Viterbi $(\max,\times)$ / Gödel $(\max,\min)$ / Tropical $(\min,+)$）；需要多路径去重综合概率时走按需 **Top-$k$ Proofs + WMC (SDD)**。
3. **严禁在增量中间态提前做幂等吸收或只存极值**：无论是置信度 $\max/\min$ 还是权限析取范式吸收律 $A \oplus (A \otimes B) = A$，在 L2 增量内部状态均必须维护**可逆计数证明袋（Counted Proof Bag）**，仅在读视图投影时计算极值或执行吸收化简。

### 1.4 向量检索与 AI 安全红线（[ADR-004](./docs/adr/ADR-004-Pure-Rust-Vector-And-AI-Native-Loop.md) & [ADR-005](./docs/adr/ADR-005-Security-ReBAC-And-Taint-Escalation.md)）
1. **纯 Rust 向量内核**：严禁重新引入 C++ `usearch` 等不透明 FFI 黑盒（已在 `deny.toml` 中硬性禁用）；`ACORN-1` 二跳穿透与 `Extended RaBitQ (1–9 bit)` 必须在纯 Rust 导航图遍历循环中原位实现。
2. **严禁回归 `32-bit SecMask`**：权限模型必须基于可变长 `PolicyTagSet`（OSS）与 `SecurityEvaluator` Trait（下游商业仓对接 Inference-Proof ReBAC）。
3. **防间接提示词注入**：所有外部非结构化来源事实/Passage 必须携带 `TrustTier::ExternalUntrusted`；任何受其影响的 `AUTO_COMMIT` Action 必须通过 `SecurityEvaluator::evaluate_action_escalation` 触发污点升级至 `HITL_APPROVAL_REQUIRED`。

---

## 2. Rust 代码风格与质量标准

- **语言版本**：Rust Edition 2024，MSRV 锁定在工作区根目录 `rust-version`。
- **零 `unsafe` 泛滥**：除 `mmap` 映射、明确封装的 SIMD 内核（`Extended RaBitQ` / `VPOPCNTDQ`）外，业务逻辑 Crate 启用 `#![forbid(unsafe_code)]`；每处 `unsafe` 必须附带 `// SAFETY:` 不变量证明注释。
- **错误处理**：库 Crate 一律使用 `thiserror` 定义结构化错误枚举；CLI / Server 入口层允许使用 `anyhow`；**严禁在非测试热路径中出现 `.unwrap()` / `.expect()`**。
- **性能与内存纪律**：
  - 热路径零无谓 `String` 分配与序列化拷贝，优先使用零拷贝切片、`Bytes` 与 `Arrow` 数组；
  - 所有图遍历、推理迭代与 `egglog` 编译必须携带显式预算上限（节点数 / 深度 / 超时 / `FairSpillPool` 内存限额）。

---

## 3. 强制测试与合规门禁（PR 合入前必须全部通过）

任何 PR 合并前必须满足以下检查：
1. `cargo fmt --all -- --check` 零格式差异；
2. `cargo clippy --workspace --all-targets -- -D warnings` 零告警；
3. `cargo deny check` 零许可证/安全告警（确保无 GPL/AGPL/禁止依赖混入）；
4. `cargo test --workspace` 100% 通过；
5. **专项不变量测试不可跳过**：
   - 改动 `ontobase-id`：必须通过 `proptest` 随机字节序单调性验证（覆盖负数 `i64`、`-0.0`/`NaN` `f64`、短字符串字典序边界）；
   - 改动 `ontobase-reasoner`：必须通过**高环密度随机删改 Property Test**（每批增量维护结果与全量从零重算结果 100% 集合相等，含自支撑幽灵环回归用例）；
   - 改动 `ontobase-segment`：必须通过并发删改下的跨模态 MVCC 零幽灵节点测试与高过滤率（$\sigma = 0.5\%, 5\%, 25\%$）Recall@10 回归测试；
   - 改动 `ontobase-kbox` / 安全层：必须通过推理越权渗透用例与 `ExternalUntrusted` 污点升级拦截用例。

---

## 4. 禁止提前开发的远期模块

以下模块明确列入 [LONG-TERM-OPTIONAL-ROADMAP.md](./docs/roadmap/LONG-TERM-OPTIONAL-ROADMAP.md)，在未达到对应量化触发阈值并经由新 ADR 批准前，**严禁在主干中提前开发**：
- 本地 NVMe Shared-Nothing Multi-Raft + Percolator 2PC；
- 独立全功能列式时序数据库内核（`ontobase-ts`）；
- 嵌套时间戳流式推理引擎（DBSP Nested Streams / FlowLog 模式）；
- `BoxEmbedding`、`PGM-Index`、独立 `GraphQL` 协议网关。
