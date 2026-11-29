<div align="center">

# OntoBase

### **The Neuro-Symbolic Ontology Database for the AI Agent Era**
**让 AI Agent 拥有可推理、可追溯、可演进、有护栏的企业级知识底座**

[![Rust](https://img.shields.io/badge/Built%20with-Rust-orange?logo=rust)](https://www.rust-lang.org/)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)
[![CI](https://github.com/MoSurge/OntoBase/actions/workflows/ci.yml/badge.svg)](https://github.com/MoSurge/OntoBase/actions/workflows/ci.yml)
[![Status](https://img.shields.io/badge/Status-Phase%200%20Active%20Development-brightgreen.svg)](./docs/roadmap/PHASE0-IMPLEMENTATION-PLAN.md)

[核心价值](#为什么选择-ontobase) · [核心特性](#核心特性) · [应用场景](#典型应用场景) · [开源与企业版](#开源版与企业版) · [开发路线](#项目进度与路线图) · [参与贡献](#参与贡献与社区)

</div>

---

> **项目状态**：OntoBase 正处于 **Phase 0 开源核心引擎密集研发期**（已完成标识符与保序编码、插件契约、双时态本地存储引擎，正在推进本体元模型与不可变图/向量段）。欢迎 Star 关注、提交 Issue 讨论或参与开源共建！

---

## 为什么选择 OntoBase？

当企业试图把 AI Agent 从「聊天 Demo」推向「核心生产系统」时，传统的「向量库 + 图数据库 + 关系库 + 一堆胶水脚本」架构往往会撞上四堵墙：

| 传统拼装方案的痛点 | OntoBase 的原生解法 |
|---|---|
| **纯向量 RAG 幻觉频发**：无法理解多跳关联与领域逻辑，高过滤条件下召回率坍塌 | **神经符号统一引擎**：将语义检索与确定性本体推理融合在单一内核中，检索即合规、推理零幻觉 |
| **多库双写失步**：主库已更新或删除，外挂向量/图库仍残留过期“幽灵数据” | **跨模态原子快照**：图关系、向量索引与全文检索共享统一 MVCC 版本，彻底消除脏读与幽灵结果 |
| **Agent 失忆且新旧知识打架**：无法区分“上个月的状态”与“今天的最新事实” | **原生双时态记忆**：同时追踪业务有效时间与系统事务时间，新事实自动归档旧状态，任意历史截面可回放 |
| **不敢给 Agent 写权限**：缺乏前置校验、后果推演与防提示词注入防线 | **有护栏的行动底座**：内置闭合约束校验、What-If 假说推演、确定性沙箱与信任污点隔离，让 Agent 行动可审计 |

**OntoBase 用一个零 GC、极速轻量的 Rust 单二进制内核，把「语义检索 + 确定性推理 + 双时态记忆 + 受控行动」合而为一。**

---

## 核心特性

### 1. 语义与逻辑合一（Neuro-Symbolic Core）
- **开箱即用的本体建模与推理**：完整支持概念继承、关系推导、规则推理与闭合世界约束校验（SHACL），显式事实与推导事实天然隔离，杜绝脏数据污染知识库。
- **每一条结论都可审计（Explainable by Design）**：原生提供推导证明链与置信度追溯（`EXPLAIN REASONING`），让 AI 的每次判断都有据可查，满足金融、医疗、工业等高合规要求。

### 2. 专为 AI Agent 打造的上下文与长期记忆
- **Token 预算最优的精准上下文**：突破传统向量切片或盲目 k-hop 展开的局限，直接输出高信息密度、结构连通且严格控制 Token 预算的语义子图，显著降低大模型幻觉与推理成本。
- **双时态演进与时间旅行**：完整保留事实的生效周期与变更历史，天然适配 Agent 情景记忆、语义记忆与状态演进，支持任意历史时间点与本体口径回放。
- **降低知识入库门槛**：支持将本体模式与约束直接导出为大模型受限解码语法，让非结构化文档与对话流低成本、零格式幻觉地沉淀为高质量结构化知识。

### 3. 一体化混合检索与开放生态
- **多模态原生混合检索**：在同一事务快照内统一支持稠密向量、多向量（适配复杂 PDF/图表文档）、稀疏关键词与图拓扑联合过滤，无外部同步延迟。
- **拥抱开放标准，拒绝格式锁定**：面向开发者提供主流图/SQL 查询范式与原生 **MCP（Model Context Protocol）** 协议接口，支持与开放数据湖格式无缝对接，避免数据孤岛。

### 4. 受控且安全的 Agent 行动能力
- **What-If 假说沙盘**：允许 Agent 在正式变更前先在隔离内存沙箱中预演决策后果与规则影响，不污染生产数据。
- **内建防注入与权限边界**：从数据入库到检索推理全链路追踪来源信任等级，防止外部非信任文本通过间接提示词注入越权触发高危操作；细粒度权限裁剪确保推导结果绝不泄露无权访问的源事实。

### 5. 极致 Rust 工程体验
- **零外部依赖，5 分钟上手**：纯 Rust（Edition 2024）构建，零 JVM/GC 停顿，提供单二进制服务与轻量嵌入式 SDK（Rust / Python），单机即可承载亿级事实与千万级向量。

---

## 整体能力全景

```mermaid
flowchart TB
    APPS["AI Agents · LLM 应用 · MCP 客户端 · 业务系统"]

    subgraph CORE["OntoBase Core (Apache-2.0 · Rust)"]
        direction LR
        API["统一接口层\nSQL/PGQ · GQL · Native MCP · Embedded SDK"]
        ENGINE["神经符号核心引擎\n混合语义检索 · 增量本体推理 · 双时态记忆 · 精准子图上下文"]
        GUARD["安全与行动护栏\n闭合约束校验 · What-If 沙盘 · 确定性行动沙箱 · 信任污点隔离"]
        STORAGE["一体化多模引擎\n双时态热存 · 图/向量/全文统一段 · 开放列存导出"]
    end

    OPEN["开放生态\nApache Iceberg · Parquet · Arrow · 外部数据流"]

    APPS <--> API
    API <--> ENGINE
    API <--> GUARD
    ENGINE <--> STORAGE
    GUARD <--> STORAGE
    STORAGE <--> OPEN
```

---

## 典型应用场景

- **企业级 AI Agent 记忆与高可信 GraphRAG**：为复杂多轮 Agent 提供可演进、可追溯、抗幻觉的长期记忆与精准上下文组装。
- **金融风控与合规决策智能**：穿透多层股权、担保与交易网络，在高频状态变化下实时输出带完整证据链与权限隔离的风险推导。
- **生物医药与科研知识发现**：融合分子/文献多模态检索与严谨的领域本体推理，加速靶点发现、适应症挖掘与临床合规审计。
- **工业数字孪生与智能运维**：将高频设备状态跃迁实时映射为拓扑故障影响推演，在安全护栏下协同运维 Agent 自动处置。

---

## 开源版与企业版

OntoBase 坚持 **Open-Core** 理念：社区开源版（本仓库，**Apache-2.0**）提供完整、独立、可直接投入单机与嵌入式生产的神经符号内核；面向超大规模与强治理企业客户，我们将提供完全兼容的 **OntoBase Enterprise** 商业版本：

| 能力维度 | OntoBase OSS（本仓库 · Apache-2.0） | OntoBase Enterprise（商业版 · 规划中） |
|---|---|---|
| **核心引擎** | 完整神经符号检索、增量本体推理、SHACL 校验、双时态记忆、What-If 沙盘、Native MCP | 100% 共享开源内核，单机数据平滑升配集群 |
| **部署与扩展** | 单机服务 / 嵌入式 SDK（Rust & Python），零外部依赖 | 云原生分布式高可用集群、弹性扩缩容与百亿级高速灌库 |
| **企业治理与演进** | 单实例版本快照与历史回放 | 多租户强隔离、类 Git 团队分支协作与零停机在线规则切换 |
| **安全与合规** | 命名空间隔离、策略标签过滤、完整证明树溯源 | 企业级细粒度关系权限（防推理越权）、客户自管密钥（BYOK）与合规审计链 |
| **行动与数据协同** | 确定性行动沙箱与安全污点拦截 | 人机协同（HITL）审批流、外部系统事务补偿、多 Agent 事件驱动与存量数据零搬迁联邦 |

---

## 项目进度与路线图

我们坚持 **工程先行、评测透明** 的原则——每一个里程碑均以可编译代码、完整自动化测试和公开可复现基准交付：

- **Phase 0 · 开源单机极速内核（当前进行中）**
  - [x] **Sprint 1**：Rust Edition 2024 Workspace、保序物理编码、词典基础、插件契约与多平台 CI
  - [x] **Sprint 2**：双时态本地持久化存储、属性块、崩溃恢复与热增量邻接视图
  - [ ] **Sprint 3–4**：本体元模型、SHACL 增量校验、受限解码导出、不可变图/向量/全文统一段
  - [ ] **Sprint 5–6**：混合增量推理引擎、溯源证明与冲突隔离
  - [ ] **Sprint 7–8**：查询执行、预算最优子图上下文、Native MCP、Python SDK 与公开评测基准（**v0.1 Release**）
- **Phase 1 · AI-Native 读写全闭环与开放湖仓**：多模态复杂文档检索、双时态 Agent 记忆巩固与衰减、开放湖仓归档协同。
- **Phase 2 · 生态完备与标准扩展**：更多语义网合规标准支持与社区生态连接器。

---

## 本地构建与验证（开发者预览）

> 前置要求：Rust `1.90+`（Edition 2024）

```bash
git clone https://github.com/MoSurge/OntoBase.git
cd OntoBase

# 运行完整测试套件
cargo test --workspace
```

---

## 参与贡献与社区

OntoBase 采用宽松友好的 **Apache License 2.0** 协议，欢迎每一位对数据库内核、知识推理或 AI Agent 基础设施感兴趣的开发者加入：

- 贡献流程与 Commit 规范：请参阅 [CONTRIBUTING.md](./CONTRIBUTING.md)
- 安全策略与漏洞上报：请参阅 [SECURITY.md](./SECURITY.md)
- 面向贡献者的架构设计与开发规范：请参阅 [docs/](./docs/architecture/00-Architecture-Overview.md) 与 [AGENTS.md](./AGENTS.md)

如果 OntoBase 的方向对你有启发，欢迎点亮右上角的 **Star** ⭐ 支持我们！
