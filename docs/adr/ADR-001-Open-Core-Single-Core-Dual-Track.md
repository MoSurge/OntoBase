# ADR-001：采用「可插拔核心 + `OntoBaseBuilder` 依赖注入」模块化架构

- **状态**：已采纳（Accepted）
- **决策日期**：2026-11-22
- **关联文档**：[00-Architecture-Overview.md](../architecture/00-Architecture-Overview.md)

## 背景（Context）
本体与语义知识基础设施需要兼顾两个核心诉求：
1. 开发者与中小团队希望零外部依赖、开箱即编译，能够在单机或进程内嵌入式形态下 5 分钟跑通本体建模、混合推理与 Agent MCP 检索；
2. 大规模生产部署与垂直行业应用往往需要替换底层存储、分布式协调、自定义访问控制、外部动作编排或异构数据联邦，且不能因为扩展需求而分叉核心引擎。

## 决策（Decision）
采用 **「单一稳定核心 + 6 大插件 Trait 契约 + `OntoBaseBuilder` 依赖注入」** 架构：

1. **纯 Apache-2.0 核心仓库（扁平化 `crates/ontobase-*`）**：
   - 100% 开源洁净、无闭源依赖或残缺占位，开箱即可 `cargo build --workspace`；
   - 默认内置零依赖单机/嵌入式完整实现（双时态本地热存、不可变统一段、L1/L2(DBSP+FBF) 混合推理、纯 Rust 过滤向量、PPR/PCST、XGrammar 导出、双时态 Agent 记忆、Native MCP 与同步 Wasmtime 沙箱）；
   - 通过 `crates/ontobase-traits` 冻结 6 大稳定扩展 Trait（`StorageBackend`、`CatalogControlPlane`、`ReasoningScheduler`、`SecurityEvaluator`、`ActionRuntime`、`FederationProvider`），并通过 `crates/ontobase-runtime` 暴露 **`OntoBaseBuilder`** 依赖注入组装器；
   - 配置 [`deny.toml`](../../deny.toml)（`cargo-deny` 许可证防火墙）严格守护 Apache-2.0 生态兼容性，并要求社区 PR 附带 DCO 签名。

2. **无分叉下游扩展模型**：
   - 任何下游应用、云托管发行版或企业版扩展，均可通过依赖核心 crates 并向 `OntoBaseBuilder` 注入自定义的 6 大 Trait 实现来按需扩展存储、共识、安全、调度与联邦能力，**100% 复用网关、查询、推理、不可变段格式与 MCP 协议，零代码分叉**。

## 否决的替代方案（Alternatives Rejected）
- **将本地存储或单一部署形态硬编码进查询与推理内核**：导致后续难以扩展分布式后端或自定义治理插件。
- **在公开核心仓混入未开源条件编译占位**：破坏开箱编译体验并增加维护负担。

## 影响与约束（Consequences）
- **正面**：开源核心 100% 独立可用、开箱编译且架构解耦清晰；同一份不可变段与本体规则可在不同运行时后端之间平滑迁移。
- **约束**：核心引擎必须严格通过 `ontobase-traits` 与 `OntoBaseBuilder` 交互，严禁在查询、推理或 MCP 层泄露具体存储后端假设。
