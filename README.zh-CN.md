<div align="center">

# OntoBase

### **面向企业决策智能与 AI Agent 时代的新一代神经符号与可行动本体数据库**
在单一零 GC 的纯 Rust 内核中，统一形式化推理、双时态演进、多模态语义锚定与安全受控行动。

[English](./README.md) · **简体中文**

[![Rust](https://img.shields.io/badge/Built%20with-Rust-orange?logo=rust)](https://www.rust-lang.org/)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)
[![CI](https://github.com/MoSurge/OntoBase/actions/workflows/ci.yml/badge.svg)](https://github.com/MoSurge/OntoBase/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/MoSurge/OntoBase?color=brightgreen)](https://github.com/MoSurge/OntoBase/releases)

[为什么是本体](#为什么是本体而非知识库) · [方案对比](#与其他本体方案的对比优势) · [架构全景](#架构全景) · [核心能力](#核心能力) · [快速开始](#快速开始) · [应用场景](#典型应用场景) · [开源与企业版](#开源版与企业版) · [文档与社区](#文档与社区)

</div>

---

## 为什么是本体而非知识库

**OntoBase 不是又一个“文档知识库”或 RAG 封装，而是以本体论（Ontology）为第一性原理构建的新一代语义与决策数据库。**

传统「知识库 / 向量库 / 松散图谱」只停留在**“信息存储与相似度召回”**层面——它们保存文本切片或弱约束的实体连线，却无法表达真实业务世界的严密概念体系、因果规则、约束边界、时间演化与行动后果。当业务进入高合规决策或自主 AI 协作阶段，缺乏本体内核的知识库必然暴露出**语义歧义、逻辑幻觉、新旧状态冲突、只读难闭环**等结构性天花板。

**本体（Ontology）**的本质，是对现实业务世界进行**形式化、可执行、可演进的统一建模**。OntoBase 将完整的**六元本体模型**直接下沉为数据库原生内核，让语义认知、逻辑推理、多模态感知与受控行动在同一份原子事实底座上严丝合缝：

| 本体六元构成 | 核心职责 | 为企业与 AI 带来的根本价值 |
|---|---|---|
| **概念体系（`TBox`）** | 定义领域类层次、关系语义、属性规范与继承结构 | 建立跨部门、跨系统、人机一致的**统一业务语义语言**，消除口径分歧 |
| **逻辑规则（`RBox`）** | 承载声明式领域公理与增量推理规则 | 让隐含关联、多层穿透与合规结论**自动浮现**，且每步推导具备可审计证明链 |
| **闭合契约（`CBox`）** | 基于闭合世界约束（SHACL）在写入瞬间执行严格校验 | 将违背业务公理的脏数据、非法状态与模型抽取幻觉**拦截在入库之前** |
| **双时态事实（`ABox`）** | 原生追踪业务有效时间与系统事务时间的高阶事实演进 | 精确区分“历史上曾生效的事实”与“当下的最新真相”，支持**语义级时间旅行** |
| **神经语义锚点（`A⁺`）** | 将稠密向量与全文语义直接锚定在本体实体上 | 打通非结构化感知与严谨符号逻辑，彻底消除多库双写带来的**幽灵结果** |
| **受控行动（`KBox`）** | 定义挂载于本体对象上的可执行业务动作、假说沙盘与安全边界 | 让本体从“只读认知模型”跃升为可预演、可审计的**行动与决策中枢** |

> 简言之：知识库回答的是“**哪段文档看起来相关**”；而 **OntoBase 本体数据库**回答的是“**根据严密的业务语义、逻辑法则与历史演进，真实世界现在处于什么状态、为什么得出该结论、以及下一步允许采取什么安全行动**”。

---

## 与其他本体方案的对比优势

本体方法论已在语义网、指标语义层、封闭商业操作型平台与 GraphRAG 工具链中演进二十余年，但现有方案往往在**严谨推理、高频动态演进、多模态 AI 融合、业务行动闭环与开源开放性**之间顾此失彼：

| 对比维度 | 传统语义网三元组库 / OWL 推理库 | 虚拟语义层 / 指标语义层 | 封闭商业操作型本体平台 | 普通知识图谱 / GraphRAG 工具 | **OntoBase** |
|---|---|---|---|---|---|
| **本体建模与形式推理** | 支持 OWL/RDF 标准，但偏重静态批处理；高频删改易触发回缩抖动或环路雪崩 | 仅做字段/指标语义映射与查询重写，缺乏深度图拓扑与递归逻辑推理 | 强于业务对象与流程编排，但缺乏标准形式化逻辑推理与自动证明链 | 弱模式“实体-边”抽取，几乎无严谨本体公理与可验证逻辑推导 | **完整六元本体内核**：零物化层次重写、无环/带环混合增量推理与可审计证明树（`EXPLAIN REASONING`） |
| **写入校验与数据治理** | 偏重开放世界假设，默认难以拦截缺漏与违背业务契约的脏数据 | 依赖底层数仓质量，缺乏原生图级闭合约束治理 | 依赖平台内部重型治理流程，定制与迁移成本高 | 抽取出什么存什么，冲突与噪声极易累积污染图谱 | **原生闭合世界契约（SHACL）**：写入前置增量校验 + 次协调冲突隔离，保障本体高洁净度 |
| **高频变更与双时态演进** | 多数面向静态知识发布，缺乏原生双时态模型与高效删改维护 | 仅映射底层快照，难以原生追踪关系与本体的联合演化历史 | 支持部分业务状态记录，但架构封闭厚重 | 增量更新易造成旧关系残留与新旧事实打架 | **原生双时态引擎**：有效时间与事务时间自动演进归档，支持任意历史截面回放 |
| **神经符号多模态融合** | 缺乏原生向量检索，需外挂拼装，存在跨库一致性断层 | 面向结构化 BI 指标，难以统一纳管非结构化多模态证据 | 需依赖闭源生态套件二次集成 | 向量与图双库拼装，高过滤条件召回坍塌且易现“幽灵数据” | **跨模态原子快照**：图拓扑、过滤稠密向量与全文检索共享统一 MVCC 版本，检索即合规 |
| **行动闭环与决策推演** | 纯只读语义查询库，无业务行动建模与假说推演能力 | 只读分析层，无法承载写回与决策动作闭环 | 核心强项（对象-关系-行动闭环），但强绑定专有平台与高昂授权 | 仅做文本问答辅助，缺乏安全写回与后果推演护栏 | **原生可行动本体**：内置 What-If 假说沙盘、确定性 Wasm 沙箱与强制污点审批防线 |
| **开放性、性能与落地门槛** | 多为重型 JVM 栈，GC 停顿明显，传统手工建本体门槛极高 | 需依附大型数仓与复杂建模团队 | 高度闭源锁定、部署极重、成本高昂 | 易上手但难入生产核心，缺乏企业级语义与治理根基 | **Apache-2.0 · 纯 Rust · 零 GC**：单二进制与 Python/Rust 嵌入式 SDK 极速起步，支持受限解码模式导出 |

**OntoBase 的三项代际融合：**
1. **升级传统形式本体**：保留形式语义与可证明推理的严谨基因，彻底补齐高频带环删改、双时态演进、闭合契约校验、零 GC 性能与原生多模态检索的工程短板。
2. **开源重塑操作型本体**：将「对象-关系-规则-行动」决策闭环与标准形式化逻辑推理、开放数据标准及 Apache-2.0 开源内核合二为一，打破闭源高墙。
3. **超越普通知识库与 GraphRAG**：以本体作为企业与 AI 共同信赖的**可执行世界模型**，而非松散的文本切片仓库。

---

## 架构全景

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./docs/assets/architecture-zh-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./docs/assets/architecture-zh-light.svg" />
  <img alt="OntoBase 架构全景 — 六元可执行本体内核" src="./docs/assets/architecture-zh-light.svg" width="100%" />
</picture>

---

## 核心能力

- **形式化本体推理与全链路可解释**：支持类/属性层次零物化重写、无环 DBSP 与带环 FBF 混合增量推导（根治自支撑幽灵环）、Viterbi / Gödel / Tropical 可逆半环证明袋、共享事件精确 WMC、次协调冲突隔离以及可无损拆分的自适应 `owl:sameAs` 等价簇。
- **原生双时态与语义时间旅行**：在显式事实、推导闭包、冲突诊断与多模态索引上统一追踪业务有效时间与系统事务时间，支持任意历史截面回放与合规审计。
- **跨模态原子快照与低门槛本体构建**：在同一 MVCC 快照内融合双向图 CSR、过滤稠密向量与全文检索，彻底消除幽灵节点；可将本体定义与 SHACL 约束导出为大模型受限解码语法（EBNF）与 JSON Schema，降低本体入库门槛。
- **可行动本体与安全护栏**：支持请求级零持久化污染的 What-If 假说推演、确定性 Wasm 行动沙箱与原子幂等提交，并内建不可绕过的污点下限——凡受 `ExternalUntrusted` 外部文本影响的自动写行动，均强制升级为人工审批。
- **AI Agent 时代的“可执行世界模型”**：输出获权、连通、严格遵循 Token 硬上限的本体子图上下文（PPR + PCST），并通过 stdio 与 Streamable HTTP 原生提供 **MCP（Model Context Protocol）** 四大工具原语（`onto_ground_entities`、`onto_expand_context`、`onto_simulate_hypothesis`、`onto_invoke_action`）。
- **纯 Rust 零 GC 与开放插件架构**：基于 Rust Edition 2024 构建，提供零外部依赖的单二进制服务与 Rust / Python 嵌入式 SDK，支持 SQL:2023 PGQ 与 ISO GQL 图模式子集，拥抱 Apache Arrow 与开放数据生态，并通过 6 大核心 Trait 保持高度可扩展、零厂商锁定。

---

## 快速开始

### 安装 Python SDK

**OntoBase v0.4.0** 新增可选的授权视图缓存、SPARQL 索引和完整证据链检索。你还可以用可吊销的句柄固定冷湖归档，并为稠密向量检索选择高召回或精确模式。详见[性能与正确性实测](docs/validation/phase2/sprint16/product/README.md)。

在 Windows x64 或 Linux x86_64（glibc 2.28+）上，使用常规 CPython 3.11–3.15 从 PyPI 安装内嵌引擎并检查原生模块版本。

```shell
python -m pip install ontobase==0.4.0
python -c "import ontobase; print(ontobase.__version__)"
```

### 5 分钟端到端体验（预编译二进制 + Python Wheel）

在仓库根目录先下载 GitHub 最新正式版的制品清单，再校验同一版本的 CLI 与 wheel。使用 Windows PowerShell 时，请将第一条命令中的 `curl` 写成 `curl.exe`。

```shell
curl -fLO https://github.com/MoSurge/OntoBase/releases/latest/download/manifest.json
python quickstart/verify.py --artifacts https://github.com/MoSurge/OntoBase/releases/latest/download --manifest manifest.json
```

脚本先核对 SHA-256，再用新建环境安装引擎，运行建模、推理、MCP、行动审批及幂等重放，最后检查冷湖交付与移除源实例后的段包恢复。

[中文 Quickstart](quickstart/README.zh-CN.md) · [最新正式版制品](https://github.com/MoSurge/OntoBase/releases/latest) · [升级与恢复边界](docs/migration-v0.4.zh-CN.md)

### Agent 接入示例

通过 MCP 连接 Claude Desktop 或 Cursor，运行受约束抽取，按业务时间审计 Agent 记忆，或把异步 SDK 接入工具循环。RDF 示例以三种格式交换数据，并在 CLI 与 Python 上查询获权的时态事实。[RDF 与 SPARQL 示例](examples/rdf-sparql/README.zh-CN.md) · [示例与客户端兼容表](examples/README.zh-CN.md) · [发布自动化与 wheel 验证](release/README.md#release-automation)

### 从源码构建与测试

前置要求：Rust `1.90+`（Edition 2024）：

```shell
git clone https://github.com/MoSurge/OntoBase.git
cd OntoBase
cargo test --workspace
```

### 可复现评测套件

七组 Release 评测覆盖带环删改、过滤 ANN、等 Token QA、恢复与跨模态 MVCC、多模态向量、记忆遥测和温冷归档。先按评测索引准备冻结向量输入与独立 Vortex、Iceberg 读者，再运行缩比档。

```shell
python benches/run.py --suite all --profile ci --seed 42 --vector-inputs target/phase1/sprint10 --output results/ci
```

[v0.2 评测命令、数据与实测分母](docs/validation/phase1/v0.2-rc/benchmarks.md) · [v0.1 报告](docs/validation/sprint8/week16/README.md)

---

## 典型应用场景

- **企业级业务本体与决策智能中枢**：打通客户、订单、供应链、合同与风控指标的跨部门概念体系，构建可推理、可 What-If 推演、可执行业务动作的企业统一数字语义底座。
- **金融风控与高合规本体推理**：穿透多层股权、担保、授信与异常交易网络，在高频状态变更下实时推导风险传导路径，输出满足监管审计的完整证明链、历史截面回放与防推理越权控制。
- **生物医药与科研领域本体发现**：将靶点、通路、分子结构、临床试验与文献多模态证据锚定在同一套严谨生物医学本体上，兼顾跨模态探索与可验证因果推理。
- **工业数字孪生与操作型运维本体**：将产线拓扑、设备机理规则与高频状态跃迁实时映射为故障根因推理与影响面推演，在安全护栏下协同人机与运维 Agent 闭环处置。
- **高可信 AI Agent 世界模型**：为复杂多轮企业 Agent 提供具备严格模式约束、双时态演进、可审计逻辑推理与防提示词注入写回护栏的底层世界模型。

---

## 开源版与企业版

OntoBase 坚持 **Open-Core** 理念。本仓库（**Apache-2.0**）提供完整、独立、可直接投入单机服务与嵌入式生产的六元本体数据库内核；面向超大规模与强治理企业客户，**OntoBase Enterprise** 基于同一开源内核平滑扩展：

| 能力维度 | OntoBase OSS（本仓库 · Apache-2.0） | OntoBase Enterprise（规划中） |
|---|---|---|
| **本体核心引擎** | 完整六元本体内核、增量规则推理、SHACL 校验、双时态、跨模态检索、What-If 沙盘、Wasm 行动、Native MCP | 100% 共享开源内核，单机本体数据平滑升配集群 |
| **部署与扩展** | 单机服务 / 嵌入式 SDK（Rust & Python），零外部依赖 | 云原生分布式高可用集群、弹性扩缩容与海量高速灌库 |
| **本体治理与演进** | 单实例版本快照与历史回放 | 多租户强隔离、类 Git 团队本体分支协作与零停机在线规则切换 |
| **安全与合规** | 命名空间隔离、策略标签过滤、防推理越权与完整证明树溯源 | 企业级细粒度关系访问控制、客户自管密钥（BYOK）与合规审计链 |
| **行动与数据协同** | 确定性 Wasm 行动沙箱、原子幂等提交与强制污点拦截 | 人机协同（HITL）审批流、外部系统事务编排与存量企业数据零搬迁联邦 |

---

## 文档与社区

OntoBase 采用宽松友好的 [Apache License 2.0](./LICENSE) 协议，欢迎每一位对本体论工程、数据库内核、形式化推理或 AI Agent 基础设施感兴趣的开发者加入：

- **版本发布与变更记录**：[GitHub Releases](https://github.com/MoSurge/OntoBase/releases) · [CHANGELOG.md](./CHANGELOG.md)
- **架构设计与决策记录**：[架构总览](./docs/architecture/00-Architecture-Overview.md) · [ADR 目录](./docs/adr/)
- **评测与快速上手**：[v0.2 评测索引](./docs/validation/phase1/v0.2-rc/benchmarks.md) · [Quickstart 指南](./quickstart/README.zh-CN.md) · [评测运行器说明](./benches/README.md)
- **贡献与安全**：[CONTRIBUTING.md](./CONTRIBUTING.md) · [SECURITY.md](./SECURITY.md) · [AGENTS.md](./AGENTS.md)

如果 OntoBase 的理念与工程实践对你有启发，欢迎点亮右上角的 **Star** 支持我们！
