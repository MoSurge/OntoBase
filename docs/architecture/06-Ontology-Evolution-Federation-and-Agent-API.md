# AI-Native 读写闭环、查询标准、行动安全与 Agent 协议契约

本文档定义 `OntoBase v3.0` 面向 **AI Agent 时代** 的端到端读写行动闭环——打通「**非结构化受限抽取写入 → SOTA 预算受限子图上下文组装 → 分级风险与污点防护的受控行动**」，并明确统一查询语言、本地本体版本演进与可扩展联邦契约。

---

## 1. AI-Native 写入闭环：从非结构化数据到合规本体（Neural-to-Symbolic）

过去本体技术难以普及的核心门槛是人工维护成本过高。`OntoBase v3.0` 将 AI 自动构建直接纳入核心读写闭环：

```mermaid
flowchart LR
    RAW["非结构化数据\nPDF / 邮件 / 工单 / 代码 / Agent 对话"] --> COMP["TBox + SHACL (CBox) 语法编译器\n一键导出 EBNF / JSON Schema"]
    COMP --> LLM["LLM 受限解码抽取\n(对接 XGrammar / LLGuidance)"]
    RAW --> LLM
    LLM -- "100% 符合本体模式的候选三元组" --> ER["实体消歧与冲突门禁\n向量+稀疏召回 -> 候选 owl:sameAs / SHACL 校验"]
    ER -- "通过校验" --> WRITE[("写入 Stated ABox +\nPassage 溯源边 + 向量锚点")]
    ER -- "发现低置信/矛盾" --> CONF["进入 _sys_conflicts 人工复核队列"]
```

1. **本体引导的受限解码抽取**：
   - `ontobase-metamodel` 原生提供 `export_constrained_grammar(target_classes, format = XGrammar | LLGuidance | JsonSchema)`，将 `TBox` 类/属性域值域与 `CBox (SHACL)` 基数/枚举/正则约束自动编译为受限解码语法；
   - 无论对接本地推理引擎（如 `vLLM / SGLang`）还是云端大模型结构化输出接口，均可从 Token 采样源头保证抽取的三元组与实体属性 **100% 语法合法、概念名零幻觉**，并自动挂载指向原文 Passage 节点的 `FactId` 溯源边与 `TrustTier` 来源信任标记。
2. **写入前沿实体消歧门禁（Entity Resolution Gate）**：
   - 抽取出的新实体在入库前经过本地 `Extended RaBitQ + Sparse` 混合检索与可选轻量 Cross-Encoder 判别；高置信命中已有实体自动关联，中等置信写入待审 `owl:sameAs` 候选（可一键无损拆分），避免知识图谱碎片化。

---

## 2. 多范式统一查询语言与 Native MCP 协议

### 2.1 查询标准聚焦
所有前端语言在网关层统一收敛至相同的 `DataFusion + Free Join + CSR` 物理执行引擎：
- **Phase 0 主力标准**：
  - **SQL:2023 PGQ（`GRAPH_TABLE ... MATCH`）+ ISO/IEC 39075（GQL，官方属性图国际标准）**：覆盖数仓、后端与图/AI 开发者生态，一条语句即可混合编写带自动本体展开的图模式匹配、向量相似度与双时态过滤；
  - **Native MCP Server**（支持 Streamable HTTP、OAuth 2.1、Elicitation 交互）。
- **Phase 2 行业合规标准**：
  - **W3C SPARQL 1.2 / RDF-star**（服务生物医药、金融监管、科研文献等存量语义网生态）。
- *远期可选备注*：独立 `GraphQL` 协议网关列入远期评估清单，不纳入核心主线。

### 2.2 Native MCP 四大核心语义原语（深度融合 SOTA GraphRAG 算法）

`OntoBase` 内置零胶水代码的原生 MCP 服务端，所有工具严格受当前会话的 `SecurityEvaluator` 与双时态视图约束：

| 原生 MCP 原语工具 | 输入契约 | 内核执行机制与 SOTA 算法保障 |
|---|---|---|
| **`onto_ground_entities`** | 自然语言片段/多模态输入、目标概念范围、Top-K、有效时间点 | 执行 `Extended RaBitQ + ACORN-1 + MUVERA (ColBERT/ColPali) + Sparse BM25 + TBox Bitmap` 神经符号混合检索，将模糊输入精确锚定为无幻觉的 `EntityId / ConceptId` 列表 |
| **`onto_expand_context`** | 种子实体集、**硬 Token 预算上限**、时间视角、是否附带证明树 | 在 `mmap CSR + L0 Delta Overlay` 上原生执行两阶段 SOTA 算法：<br>1. **HippoRAG 2（Personalized PageRank）**：在「本体实体 + 原文 Passage」异构二分图上单步跑出全局多跳关联度分布（带超级节点度数归一化）；<br>2. **G-Retriever（Prize-Collecting Steiner Tree, PCST）**：将相关性设为 Prize、序列化 Token 数设为 Cost，在**严格不超 Token 预算**前提下求解连通且信息密度最高的最小语义子图，同步执行 Inference-Proof 溯源权限过滤并输出 `Stated/Inferred` 证明链 |
| **`onto_simulate_hypothesis`** | 临时假说增删事实集（`OverlayDelta`）、目标验证查询 | 在 L3 内存沙箱叠加假说执行即时 SHACL 校验与局部推理，输出影响面、违例与冲突诊断而不污染生产库（What-If 因果推演） |
| **`onto_invoke_action`** | `KBox` Action 名称、结构化参数、幂等键、调用者身份 | 经过不可绕过的风险与来源污点安全门禁：低风险且无非信任污点时在 `Wasmtime` 确定性事务中校验前置条件并提交；高危或沾染非信任污点时强制拦截并要求人工审批 |

---

## 3. 分级风险行动层（`KBox`）与间接提示词注入防线

1. **分级风险与不可绕过的安全下限**：
   - 每个 `KBox` Action 强制声明风险级别：`READ_ONLY`、`AUTO_COMMIT`、`HITL_APPROVAL_REQUIRED`；
   - 核心运行时（`ontobase-runtime::OntoBase::invoke`）在分发至 `ActionRuntime` 插件前强制执行不可绕过的安全下限校验（即使自定义插件误返回 `Allow` 亦会被拦截），并通过 `ActionInvocation::idempotency_key` 保证幂等语义；
   - 默认提供同步确定性 `Wasmtime` 沙箱，同时通过 `ActionRuntime` Trait 支持下游按需接入异步人工审批工作流与外部系统编排。
2. **AI 原生防注入与信任污点传播机制（Indirect Prompt Injection Guard）**：
   - 面向 AI Agent 检索外部非结构化文档（邮件、工单、网页）时极易遭受**间接提示词注入**的风险，内核为所有事实与 Passage 强制标注信任等级（`TrustTier`: `SYSTEM_VERIFIED` / `USER_DIRECT` / `EXTERNAL_UNTRUSTED`）；
   - `onto_expand_context` 返回严格结构化边界封装（将已验证符号三元组与外部非信任原文 Passage 物理隔离标识），降低大模型把文本数据误作指令执行的概率；
   - **污点触发审批升级（Taint-Based Escalation）**：若某次 Agent 决策上下文中引入了 `EXTERNAL_UNTRUSTED` 来源的事实或片段，即便目标 `KBox` Action 原定为 `AUTO_COMMIT`，核心安全门禁也强制将其**升级为 `HITL_APPROVAL_REQUIRED`**，从基础设施层阻断恶意文档劫持 Agent 改写核心库的攻击链。

---

## 4. 本体版本快照演进与可扩展外部数据源接口

1. **语义时间旅行与沙箱分支（`AS OF VERSION / VALID TIME`）**：
   - 每次本体模式变更（`SchemaEpoch`）与数据提交（`CommitEpoch`）通过控制面 `SemanticSnapshot` 原子绑定，支持按历史本体口径与历史有效时间精确回放；
   - 支持创建隔离本体分支并对比规则变更前后的推导差异（`DIFF ENTAILMENT`），为规则迭代提供安全沙箱验证。
2. **外部数据源解耦契约（`FederationProvider` Trait）**：
   - 核心底层通过轻量 `TableHandle`（映射 ID、提供方标识、资源键与有序 `ColumnMeta`）声明虚拟外部表契约，查询层负责将其桥接至 `DataFusion` `TableProvider`；
   - 开源核心默认支持本地 Parquet / Vortex / CSV / Iceberg 导入导出，同时允许下游按需实现异构外部数据库或时序系统的虚拟联邦连接器。
