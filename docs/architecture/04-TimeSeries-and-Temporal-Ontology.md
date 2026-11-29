# 双时态 Agent 记忆与 `Stream-to-State` 迟滞状态桥接

本文档阐述 `OntoBase v3.0` 对**时间维度语义**的架构设计：
1. **做减法**：不从零自研一套全功能独立时序数据库引擎（列入远期可选评估清单），避免偏离本体与语义推理主航道；
2. **做加法**：聚焦两大高价值核心能力——面向 AI Agent 的 **双时态长期记忆生命周期引擎（对标 Zep / Graphiti）**，以及防止高频遥测冲垮推理层的 **`Stream-to-State` 迟滞状态桥接器**（轻度时序复用统一 `Vortex` 列块，外部海量时序源可通过 `FederationProvider` Trait 扩展对接）。

---

## 1. 本体时间语义的四态分类与物理承载收束

`OntoBase v3.0` 在元模型与运行时显式区分四类截然不同的时间尺度对象，统一收敛到两套物理格式（不引入私有独立时序库格式）：

| 本体时间类别 | 典型领域与 AI Agent 对象 | 生命周期与读写特征 | 物理承载平面 |
|---|---|---|---|
| **1. 慢变延续体（Continuant）** | 设备资产、企业主体、患者档案、TBox 概念 | 低频更新、强拓扑关系、需 SHACL 与推理 | 热 KV + 不可变统一段（CSR/向量共置） |
| **2. 双时态事实与语义记忆（Bitemporal Semantic Fact）** | 股权变更历史、用药周期、Agent 提炼的用户偏好与业务状态 | 携带业务有效期 $[t_{\text{valid\_from}}, t_{\text{valid\_to}})$ 与事务时间 $t_{\text{tx}}$；同 `(S, P, O)` 可有多段历史区间 | 热 KV 双时态主键（`~ValidStart` 进主键防覆盖）+ `Iceberg v3` 归档 |
| **3. 情景记忆事件（Episodic Memory）** | Agent 对话轮次、工具调用轨迹、观测摘要、工单流水 | 按会话/实体时间线追加，具时间衰减特性，后台定期巩固提炼为语义记忆 | 不可变统一段（挂载 Passage 向量）+ `Vortex` 按时间分块自动 TTL 归档 |
| **4. 高频遥测观测流（`@stream_bridge` High-Freq Telemetry）** | 100Hz 工业传感器、逐笔盘口行情、海量物联网点位 | 极高吞吐只追加，**绝不直接生成三元组或触发逐点推理** | 经 **`Stream-to-State` 迟滞桥接器**降噪后仅发射离散状态区间进 ABox；轻度原始明细存统一 `Vortex` 列块，外部海量时序源经 `FederationProvider` 适配 |

---

## 2. AI Agent 双时态长期记忆生命周期引擎（`ontobase-memory`）

传统 RAG 将对话记录切片塞进向量库，无法回答「*用户上个月负责项目 A，这周调到了项目 B，当前状态是什么？*」，也无法避免旧知识与新事实在检索时互相打架。借鉴 **Zep / Graphiti**，并将本体版本治理与 Agent 记忆生命周期原生耦合，`OntoBase` 内置三层 Agent 记忆模型：

```mermaid
flowchart LR
    CONV["Agent 对话 / 工具轨迹 / 文档流"] --> EP["1. 情景记忆层 (Episodic)\n保留原始 Passage + 会话时间线 + 向量锚点"]
    EP -- "TBox/SHACL 受限解码抽取" --> CONTRA{"双时态冲突与替代检测\n(对比当前有效 Semantic 事实)"}
    CONTRA -- "新事实替代旧状态" --> INVAL["自动闭合旧事实 ValidEnd = t_now\n写入新事实 ValidStart = t_now\n(历史 100% 可回溯, 零覆盖丢失)"]
    CONTRA -- "矛盾但均未明确替代" --> CONF["进入 _sys_conflicts 隔离表\n等待高置信源或人工裁决"]
    INVAL --> SEM["2. 语义记忆层 (Semantic)\n受本体约束与推理保护的长期事实图"]
    EP -- "后台异步 Memory Consolidation" --> SEM
    SEM -- "高频成功路径沉淀" --> PROC["3. 程序记忆层 (Procedural)\n可复用 KBox 技能契约与规则模板"]
```

### 三项核心记忆原语
1. **新事实自动失效旧区间（Automatic Temporal Invalidation）**：
   - 对于在 `TBox` 中声明为 `@functional_at_time`（任一时刻单值）的属性（如 `:currentProject`、`:legalRepresentative`、`:shippingAddress`），当新事实带着更新的 `ValidStart` 写入时，内核事务**自动将旧有效事实的 `ValidEnd` 闭合为新事实的 `ValidStart`**，而不是暴力物理覆盖，同时向 L2 推理引擎发送旧状态撤回（`-1`）与新状态生效（`+1`）的原子差分。
   - 依赖 `01` 文档中的 **`~ValidStart` 主键布局**，同一主客体反复变更的完整历史时间轴 100% 精确保留，支持 `AS OF VALID TIME` 任意历史截面重放。
2. **后台记忆巩固（Asynchronous Memory Consolidation）**：
   - 短期对话与轨迹先以极低延迟落入 **Episodic 情景层**（同时建立与实体的二分关联边，供 `HippoRAG 2` PPR 检索）；
   - 后台异步巩固管线按会话结束或时间窗口，将零散的情景片段经受限解码归并提炼为结构化、去重、带溯源 `FactId` 指向源对话片段的 **Semantic 长期事实**，防止碎片噪音污染核心本体。
3. **活数据衰减与重要性评分（Temporal & Access Decay）**：
   - 每条情景记忆与低置信探索事实维护轻量访问热度与时间衰减因子 $w_{\text{decay}}(t) = w_0 \cdot e^{-\lambda (t - t_{\text{last\_access}})}$（结合巩固次数强化）；
   - 衰减因子仅用于 Agent 上下文检索排序与冷归档淘汰优先级（高价值语义事实与合规核心事实可标记 `@immortal` 免疫衰减），确保 Agent 长期运行数月后上下文依然高度聚焦。

---

## 3. 动静隔离核心壁垒：`Stream-to-State` 迟滞状态桥接器

在工业数字孪生（W3C `SOSA/SSN` / `Brick Schema`）、生命体征监控与高频风控场景，若将 100Hz 传感器采样直接写为三元组，1 万台设备每天即可产生 $864$ 亿个实例与灾难性的「连续推理风暴（Reasoning Storm）」。`OntoBase` 内置 **`Stream-to-State` 迟滞状态桥接器**：

```mermaid
flowchart LR
    STREAM["高频遥测 / 事件流\n(内存通道 / Arrow 流 / 自定义流输入)"] --> BRIDGE["Stream-to-State 迟滞状态桥接器\n滑动窗口 / 双阈值施密特触发器 / CEP 模式"]
    STREAM -- "原始明细旁路归档" --> RAW["统一 Vortex 列块 (ALP / Delta-of-Delta 压缩)\n或经 FederationProvider 对接外部时序存储"]

    BRIDGE -- "过滤 >99.9% 抖动噪声!\n仅发射离散语义状态区间变更" --> ABOX[("OntoBase ABox 热存储\n(:Transformer_T9, :hasHealthState, :OverheatingAlert)\nvalid=[t_enter, +INF) -> 触发 DBSP/FBF 联动推理")]
```

### 3.1 声明式迟滞去抖语法（杜绝临界点震荡）
通过双阈值施密特触发器（上穿 $\theta_{\text{high}}$、下穿 $\theta_{\text{low}}$）与持续时长窗口 $\Delta t_{\text{hold}}$ 过滤临界毛刺：
```sql
CREATE STREAM BRIDGE :OverheatingBridge
  OBSERVE ?asset :oilTemperature ?val AT ?ts
  WINDOW SLIDING('30s') HAVING AVG(?val) >= 85.0 FOR '60s'
  RECOVER WHEN AVG(?val) <= 78.0 FOR '60s'
  EMIT BITEMPORAL STATE (?asset, :hasHealthState, :OverheatingAlert);
```
- **状态进入**：仅向 `ABox` 写入**唯一一条**开启有效区间的显式事实 `valid=[t_enter, +INF)`，触发 L2 推理引擎毫秒级推导受影响的下游拓扑链路；
- **持续高温期**：每秒数千次原始采样全部走明细旁路，对 `ABox` 与推理层产生 **0 次写入冲击**；
- **状态恢复**：指标持续回落至 `78.0` 以下后，闭合该 `FactId` 对应记录的 `ValidEnd = t_exit` 并注入撤销差分，下游衍生告警闭包精准消退。

---

## 4. 统一 `Vortex` 轻时序与外部时序源扩展

1. **内置轻度时序支持（`Vortex` 列块）**：
   - 不维护私有 TS-Chunk 格式，直接复用 `01` 文档中的 **Rust 原生 `Vortex` 列块**（原生内置 **ALP** 无损浮点 SIMD 压缩与 **Delta-of-Delta / RLE** 级联编码，体积压缩 $15\times \sim 40\times$，整时间块按 TTL 淘汰零 LSM 墓碑）；
   - 通过 `(Asset_EntityId: u64, PredId: u32)` 无 IRI 序列键关联慢变本体实体，足以满足单机中低频遥测、Agent 指标与开发测试需求。
2. **外部时序源扩展边界**：
   - 面对超大规模存量专业时序存储，可通过 `FederationProvider` Trait 注册虚拟时序表映射：查询引擎先在本地本体与 CSR 中完成拓扑剪枝得出目标 `Asset_EntityId` 集合，再将时间范围与聚合算子下推外部数据源执行并零拷贝融合。
