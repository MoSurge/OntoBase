# AI-Native 读写闭环、在线本体演进、联邦接入与 Agent 协议契约

本文档定义 `OntoBase v3.0` 作为 **AI Agent 时代基础设施** 的灵魂层——打通「**非结构化受限抽取写入 → SOTA 预算受限子图上下文组装 → 带 HITL 审批与 Saga 补偿的受控行动**」全闭环，并补齐商业集群版的类 Git 零停机演进、OBDA 存量虚拟联邦与百亿级高速冷启动灌库。

---

## 1. AI-Native 写入闭环：从非结构化数据到合规本体（Neural-to-Symbolic）

过去 20 年本体技术难以普及的最大瓶颈是**「人工构建与维护本体成本过高」**。`OntoBase v3.0` 将 AI 自动构建直接纳入内核读写闭环：

```mermaid
flowchart LR
    RAW["非结构化企业数据\nPDF / 邮件 / 工单 / 代码 / Agent 对话"] --> COMP["TBox + SHACL (CBox) 语法编译器\n一键导出 EBNF / JSON Schema"]
    COMP --> LLM["LLM 受限解码抽取\n(对接 XGrammar / LLGuidance)"]
    RAW --> LLM
    LLM -- "100% 符合本体模式的候选三元组" --> ER["实体消歧与冲突门禁\n向量+稀疏召回 -> 候选 owl:sameAs / SHACL 校验"]
    ER -- "通过校验" --> WRITE[("写入 Stated ABox +\nPassage 溯源边 + 向量锚点")]
    ER -- "发现低置信/矛盾" --> CONF["进入 _sys_conflicts 人工复核队列"]
    WRITE -- "商业版: Variant 长尾属性聚类" --> IND["Schema Induction 自动本体演化\n自动开 Git 分支 + DIFF ENTAILMENT 报告待审批"]
```

1. **本体引导的受限解码抽取（OSS 单机版内置）**：
   - `ontobase-metamodel` 原生提供 `export_constrained_grammar(target_classes, format = XGrammar | LLGuidance | JsonSchema)`，将 `TBox` 类/属性域值域与 `CBox (SHACL)` 基数/枚举/正则约束自动编译为受限解码语法；
   - 无论对接本地 `vLLM / SGLang` 还是云端大模型结构化输出接口，均可从 Token 采样源头保证抽取的三元组与实体属性 **100% 语法合法、概念名零幻觉**，并自动挂载指向原文 Passage 节点的 `FactId` 溯源边。
2. **写入前沿实体消歧门禁（Entity Resolution Gate）**：
   - 抽取出的新实体在入库前先过一遍本地 `Extended RaBitQ + Sparse` 混合检索与可选轻量 Cross-Encoder 判别；高置信命中已有实体自动关联，中等置信写入待审 `owl:sameAs` 候选（可一键无损拆分），避免知识图谱快速碎片化。
3. **渐进式本体发现与自动分支提议（Schema Induction，商业集群版）**：
   - 业务初期允许以半结构化 `Variant` 溢出属性先快速写入（Schema-on-Read）；
   - 后台演化流水线定期对 `_variant_overflow` 高频字段与未分类实体嵌入做聚类分析，由大模型提议新概念类、新属性与 SHACL 规则，并**自动创建一条独立的 Git 本体分支 + `DIFF ENTAILMENT` 影响面报告**，交由领域专家一键 Review 合并——让本体随业务自生长，同时绝对可控。

---

## 2. 多范式统一查询语言与 Native MCP / A2A 协议

### 2.1 查询标准聚焦（去冗余、对标国际主流）
所有前端语言在网关层统一收敛至相同的 `DataFusion + Free Join + CSR` 物理执行引擎：
- **Phase 0 主力标准（OSS & ENT）**：
  - **SQL:2023 PGQ（`GRAPH_TABLE ... MATCH`）+ ISO/IEC 39075（GQL，官方属性图国际标准）**：覆盖最庞大的数仓、后端与 Cypher/AI 开发者生态，一条语句即可混合编写带自动本体展开的图模式匹配、向量相似度与双时态过滤；
  - **Native MCP Server**（支持 Streamable HTTP、OAuth 2.1、Elicitation 审批交互）。
- **Phase 2 行业合规标准**：
  - **W3C SPARQL 1.2 / RDF-star**（服务生物医药、金融监管、科研文献等存量语义网客户）。
- *远期可选备注*：原规划中的 `GraphQL` 网关移出核心范围，交由社区或外部轻量代理层按需提供。

### 2.2 Native MCP 四大核心语义原语（深度融合 SOTA GraphRAG 算法）

`OntoBase` 内置零胶水代码的原生 MCP 服务端，所有工具严格受当前会话的 `SecurityEvaluator`（OSS PolicyTag / ENT Inference-Proof ReBAC）与双时态视图约束：

| 原生 MCP 原语工具 | 输入契约 | 内核执行机制与 2025–2026 SOTA 算法保障 |
|---|---|---|
| **`onto_ground_entities`** | 自然语言片段/多模态输入、目标概念范围、Top-K、有效时间点 | 执行 `Extended RaBitQ + ACORN-1 + MUVERA (ColBERT/ColPali) + Sparse BM25 + TBox Bitmap` 神经符号混合检索，将模糊输入精确锚定为无幻觉的 `EntityId / ConceptId` 列表 |
| **`onto_expand_context`** | 种子实体集、**硬 Token 预算上限**、时间视角、是否附带证明树 | 在不可变段 `mmap CSR` 上原生执行两阶段 SOTA 算法：<br>1. **HippoRAG 2（Personalized PageRank）**：在「本体实体 + 原文 Passage」异构二分图上单步跑出全局多跳关联度分布（带超级节点度数归一化）；<br>2. **G-Retriever（Prize-Collecting Steiner Tree, PCST）**：将相关性设为 Prize、序列化 Token 数设为 Cost，在**严格不超 Token 预算**前提下求解连通且信息密度最高的最小语义子图，同步执行 ReBAC 溯源权限过滤并输出 `Stated/Inferred` 证明链 |
| **`onto_simulate_hypothesis`** | 临时假说增删事实集（`OverlayDelta`）、目标验证查询 | 在 L3 内存沙箱叠加假说执行即时 SHACL 校验与局部推理，输出影响面、违例与冲突诊断而不污染生产库（What-If 因果推演） |
| **`onto_invoke_action`** | `KBox` Action 名称、结构化参数、幂等键、调用者身份 | 按 Action 风险等级路由：<br>- 纯内部状态变更在 `Wasmtime` 确定性事务中校验前置条件并提交；<br>- 高危操作自动挂起进入 **HITL 人工审批态**；外部系统副作用走 **Outbox / Saga 补偿事务** |

---

## 3. 企业级行动层（`KBox`）：HITL 人工审批、Saga 补偿与 A2A 事件黑板

针对现实生产中「Wasm 沙箱无法与外部 ERP/K8s API 共处同一 SSI 事务」以及「企业不敢放任 Agent 无审批改写核心系统」两大痛点，商业集群版（`enterprise-kbox`）在开源同步 `Wasmtime` 沙箱之上补齐三项核心能力：

1. **分级风险与 Human-in-the-Loop（HITL）审批状态机**：
   - 每个 `KBox` Action 声明风险级别：`READ_ONLY`、`AUTO_COMMIT`（低风险自动提交）、`HITL_APPROVAL_REQUIRED`（高危人工签批）；
   - 触发高危 Action 时，内核自动运行 `onto_simulate_hypothesis` 生成「**变更影响面与下游推导扩散报告**」，通过 MCP Elicitation / 企微 / Slack / 工单系统挂起等待授权人员签批；获批后校验快照版本号（乐观锁防审批期间底层状态漂移）再恢复执行。
2. **外部副作用的 Durable Execution + Outbox / Saga 补偿事务**：
   - 将 Wasm 确定性逻辑严格限定在本体状态变迁与**外部调用意图写入（Transactional Outbox）**；
   - 独立 Durable Worker 消费 Outbox，按幂等键调用外部 ERP / 支付 / K8s API；若下游失败或超时，自动触发预设的 **Saga 补偿 Action** 并将本体状态回滚至一致态，全程写入不可篡改审计链。
3. **响应式本体事件订阅（Event-Driven Multi-Agent / A2A 黑板）**：
   - 支持多个专业 Agent 订阅特定本体状态跃迁事件（如 `Stream-to-State` 产出 `:OverheatingAlert`、`_sys_conflicts` 出现高优冲突、或某业务实体进入 `:HighRiskContagion` 推导闭包），由语义事件主动推送唤醒对应 Agent，替代低效轮询。
4. **AI 原生防注入与信任污点传播机制（Indirect Prompt Injection Guard，v3.0 安全补强）**：
   - 面向 AI Agent 检索外部非结构化文档（邮件、工单、网页）时极易遭受**间接提示词注入（Indirect Prompt Injection）**的风险，内核为所有事实与 Passage 强制标注信任等级（`TrustTier`: `SYSTEM_VERIFIED` / `USER_DIRECT` / `EXTERNAL_UNTRUSTED`）；
   - `onto_expand_context` 返回严格结构化边界封装（将已验证符号三元组与外部非信任原文 Passage 物理隔离标识），降低大模型把文本数据误作指令执行的概率；
   - **污点触发审批升级（Taint-Based Escalation）**：若某次 Agent 决策上下文中引入了 `EXTERNAL_UNTRUSTED` 来源的事实或片段，即便目标 `KBox` Action 原定为 `AUTO_COMMIT`，策略引擎也自动将其**强制升级为 `HITL_APPROVAL_REQUIRED`**，从基础设施层彻底阻断「外部恶意文档劫持 Agent 修改核心业务库」的攻击链。

---

## 4. 商业集群版专属企业治理：类 Git 演进、OBDA 联邦与百亿灌库

### 4.1 零停机在线本体演进与类 Git 分支（OSS 本地单分支 / ENT 多分支蓝绿切换）
```sql
CREATE ONTOLOGY BRANCH risk_model_v3 FROM main;
USE BRANCH risk_model_v3;
-- 零拷贝共享 main 分支的底层不可变 Segment 与 Stated 快照
ALTER RULE :SupplyChainContagion SET CONFIDENCE_DECAY = 0.85;
-- 一键对比新旧规则在真实快照上的推导差异（新增 / 消失 / 冲突告警）
DIFF ENTAILMENT risk_model_v3 AGAINST main LIMIT 100;
```
- **零拷贝分支原理**：得益于 `01` 文档的不可变内容寻址 Segment 与 Zero-Disk 对象存储，创建分支只需复制极轻量的 Manifest 指针，仅针对变更规则计算叠加增量层（Overlay）。
- **蓝绿双缓冲无停机切换（商业集群版）**：合并回 `main` 时，控制面分配 `SchemaEpoch_Next`，弹性 IVM 集群启动独立影子流水线重算并追平实时写入流；追平后 `OpenRaft` 单次原子切换默认读指针，在线业务 P99 零抖动且支持秒级一键回滚。

### 4.2 存量异构数据零搬迁虚拟联邦（Hybrid OBDA，商业集群版）
对标 `Ontop VKG`，复用 `DataFusion` `TableProvider` 将企业存量 PostgreSQL / MySQL / Oracle / Snowflake / ClickHouse / GreptimeDB 映射为虚拟本体类与属性：
```sql
CREATE VIRTUAL MAPPING :ErpOrderMapping
SOURCE POSTGRES "postgres://erp-ro.internal:5432/sales"
QUERY "SELECT order_id, cust_id, total_amount, status FROM orders"
MAP OBJECT entity(:Order, order_id) A :PurchaseOrder
    WITH :placedBy -> entity(:Customer, cust_id),
         :orderAmount -> total_amount,
         :orderStatus -> status;
```
- **零搬迁查询下推**：涉及 `OWL 2 QL` 层次展开的查询自动改写下推为外部源库原生 SQL 执行；
- **渐进式物化切换**：当某虚拟概念需参与高频向量检索、PPR 游走或深层递归推理时，仅需将映射切换为 `MATERIALIZED VIA CDC`，无缝接入 Debezium / Kafka CDC 流转为本地托管段，上层查询与 Agent 代码零改动。

### 4.3 百亿级冷启动高速灌库通道（Direct Segment & SST Ingestion，商业集群版）
针对百亿级初始存量知识图谱冷启动：
1. 无状态 DataFusion 计算池并行读取源 Parquet / Vortex / CSV / RDF，分布式完成 `BLAKE3` 去重、`FSST` 字典训练与 `64-bit EntityId / 32-bit PredId` 批量编码；
2. 全局外部排序后**绕过在线写路径直接流式生成不可变统一段**（含 `SlateDB` SST、已构建的 `mmap CSR`、`Extended RaBitQ` 向量块与初始全量不动点 `Inferred` 闭包段）落盘至对象存储；
3. 控制面通过单次 `OpenRaft` Manifest 提交原子挂载全部新段，冷启动导入吞吐较在线事务写入提升 **$20\times \sim 50\times$**。
