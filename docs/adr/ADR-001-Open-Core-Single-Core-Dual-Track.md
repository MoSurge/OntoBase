# ADR-001：采用「同核双轨 · 物理双仓」Open-Core 架构与 `OntoBaseBuilder` 依赖注入

- **状态**：已采纳（Accepted）
- **决策日期**：2026-11-22
- **关联文档**：[00-Architecture-Overview.md](../architecture/00-Architecture-Overview.md)

## 背景（Context）
本体与语义知识基础设施面临三重工程与商业权衡：
1. 如果首版就做重资产分布式集群，冷启动门槛高、研发周期长，开发者无法 5 分钟上手，社区生态难以起势；
2. 如果单机开源版与商业集群版各自独立实现存储与推理内核，将迅速演变为两套分裂代码库，造成双倍维护成本与升级迁移断层；
3. 如果将开源核心与商业闭源代码塞入同一个仓库，容易引发许可证扫描告警、闭源路径缺失导致公开仓无法编译、或误推闭源源码至公网的严重安全事故。

## 决策（Decision）
采用 **「同核双轨 · 物理双仓（Single Core, Pluggable Plane, Dual-Repo）」Open-Core 架构**：

1. **公开开源主仓（`ontobase`，Public · Apache-2.0）**：
   - 100% 开源洁净，扁平化组织于 `crates/ontobase-*`，不包含任何闭源源码或残缺占位；
   - 提供单二进制服务 + Rust/Python 嵌入式 SDK（`pip install ontobase`），零外部依赖，完整覆盖双时态热存、不可变统一段、L1/L2(DBSP+FBF) 混合推理、纯 Rust 过滤向量、PPR/PCST、XGrammar 导出、双时态 Agent 记忆、Native MCP 与同步 Wasmtime 沙箱；
   - 通过 `crates/ontobase-traits` 冻结 6 大核心插件 Trait（`StorageBackend`、`CatalogControlPlane`、`ReasoningScheduler`、`SecurityEvaluator`、`ActionRuntime`、`FederationProvider`），并通过 `crates/ontobase-runtime` 暴露 **`OntoBaseBuilder`** 依赖注入组装器；
   - 配置 [`deny.toml`](../../deny.toml)（`cargo-deny` 许可证防火墙）自动阻断 `GPL / AGPL / LGPL / SSPL` 传染性依赖，并要求社区 PR 附带 DCO 签名。

2. **独立私有商业仓（`ontobase-enterprise`，Private · Commercial，Phase 1 启动时创建）**：
   - 以 **Git Submodule（或锁定 Commit/Tag 的 Cargo Git 依赖）** 引入公开主仓 `ontobase`，仅存放 6 大商业 Trait 实现（`SlateDB`、`OpenRaft`、分布式 IVM、Inference-Proof ReBAC、HITL/Saga、OBDA/TSDB 联邦）与 K8s Operator / 计费控制面；
   - 商业二进制入口仅需通过 `OntoBaseBuilder` 替换注入商业 Trait 实现（~50 行组装代码），**100% 复用开源主仓网关、查询、推理、段格式与 MCP 协议，零代码分叉**；
   - 本地跨仓联调采用 Cargo 原生 `[patch]` 指向同级开源目录，确认 Trait 变更后先合公开仓 PR、再在商业仓 bump 依赖版本。

## 否决的替代方案（Alternatives Rejected）
- **单仓库混合目录（同仓放 `core/` + `enterprise/`）**：容易出现公开仓缺 crate 无法编译、误推闭源代码、或企业法务对双许可目录产生顾虑。
- **单私有主仓 + Copybara 裁剪同步公开仓**：外部社区 PR 反向合并成本极高，损害开源社区活力。
- **单公开仓 + `ee/` 明文商业源码**：商业代码全公开暴露，易被去除 License 校验直接商用白嫖。

## 影响与约束（Consequences）
- **正面**：编译器物理保证核心层不可能反向依赖商业层；开源仓 100% 开箱编译且零法务污染；单机数据文件上传对象存储即可零代码升配商业集群。
- **约束**：Phase 0 必须尽早稳定 `ontobase-traits` 与 `OntoBaseBuilder` 接口；Phase 0 期间全力聚焦公开主仓，待内核稳定后再拉起私有商业仓以避免早期双仓同步内耗。
