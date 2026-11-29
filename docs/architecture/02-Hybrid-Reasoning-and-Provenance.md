# 分层混合语义推理、代数严密溯源与 Inference-Proof 安全架构

本文档阐述 `OntoBase v3.0` 的核心推理内核设计——重点解决传统增量推理在**带环递归删除回缩**、**概率置信度半环分配律**、**吸收半环与减法冲突**及**大等价簇 `owl:sameAs` 扇出**上的四大理论与工程难题。

---

## 1. 本体推理的计算本质与 v3.0 数学红线

1. **多项式可计算边界**：严格锚定 W3C **OWL 2 QL**（$AC^0$ 数据复杂度，查询重写）与 **OWL 2 RL + 分层安全 Datalog**（PTIME，增量物化），绝不承诺不可判定的完整 OWL Full。
2. **严禁对带环递归滥用单层整数计数**：传统 Counting Algorithm（单层 Z-set 整数权重 $w(f) \in \mathbb{Z}^+$）**仅对无环规则成立**；在存在环路（股权交叉持股、供应链闭环、对称/传递关系）的图上，单层计数会导致路径数发散与删除根边后的**自支撑幽灵环（Self-Supporting Cycle）**永不消失。
3. **置信度与权限必须满足代数律**：非分配律的 Noisy-OR 组合不能作为半环压入代数优化与增量流；幂等吸收律或仅保留极值会破坏群减法逆元，严禁提前在增量状态层丢弃分支。

---

## 2. 三层自适应混合推理调度（L1 重写 + L2 双引擎混合增量 + L3 按需沙盘）

本体编译器在 `RBox` 注册阶段对所有规则进行静态依赖图分析（Tarjan SCC 强连通分量缩点），自动将规则分流至最匹配的执行引擎：

```mermaid
flowchart LR
    Q["PGQ / GQL / MCP / SPARQL 查询"] --> OPT["双层查询编译器"]
    W["OLTP / AI 受限抽取写入"] --> SHACL["CBox: SHACL 闭合世界增量校验"]
    SHACL -- "通过落盘" --> HOT[("热存储 Stated 事实区")]
    SHACL -- "违例拦截" --> ERR["返回结构化约束诊断"]

    HOT -- "L1: 类/属性层次位图扫描" --> EXEC["DataFusion + Free Join 执行器"]
    OPT -- "L1: OWL 2 QL 零物化重写" --> EXEC

    HOT -- "增量变更流 Delta" --> ROUTER{"RBox Tarjan SCC 拓扑分层器"}
    ROUTER -- "L2-A: 平凡 SCC (无环/有界跳数/冲突检测)" --> DBSP["DBSP Z-set 增量电路\nO(Delta) 严格整数权重维护"]
    ROUTER -- "L2-B: 非平凡 SCC (带环递归/传递闭包)" --> FBF["RDFox 风格 FBF 增量引擎\n无 Trace 内存爆炸 + 彻底杜绝幽灵环"]
    DBSP --> INF[("物化闭包 Inferred 事实区\n+ _sys_conflicts 隔离诊断表")]
    FBF --> INF
    INF --> EXEC

    OPT -- "L3: 探索规则 / Magic Sets / What-If" --> EXEC
    EXEC --> SEC["读视图权限吸收化简 + Inference-Proof 裁剪"] --> RES["结果集 + EXPLAIN REASONING / WMC 置信度"]
```

### 2.1 第一层（L1）：零物化查询时重写（面向 `OWL 2 QL`）
- **适用范围**：`rdfs:subClassOf`、`rdfs:subPropertyOf`、`owl:equivalentClass`、`owl:inverseOf`、`rdfs:domain / range`。
- **机制**：写入路径零物化、零副本膨胀。查询编译器直读常驻内存的 `ArcSwap<ImmutableTBoxSnapshot>`（经等价类 SCC 缩点后的 Tree-Cover 区间 `[pre, post]` + 2-Hop 跨边编码），瞬间将父类谓词展开为紧凑 `RoaringBitmap` 子类集合，下推至 `CF_POS` / 不可变段位图执行高速合并扫描。

### 2.2 第二层（L2）：SCC 拓扑分层的双引擎混合增量物化
为解决「无环规则与带环规则相互级联（如 `PropertyChain` → `TransitiveClosure` → `RiskAlert`）」时的跨引擎一致性问题，编译器通过 **Tarjan 强连通分量（SCC）算法** 将 `RBox` 规则依赖图缩点为严格无环的 **分层缩点图（Condensation DAG）**：
- **每个微批（`CommitEpoch`）严格按缩点拓扑序逐层执行**：上游层收敛后，仅向下游层发射净增量差分（Net Z-set Delta `+1/-1`），保证跨引擎语义 100% 确定且无中间态撕裂；
- **按 SCC 性质自动选型子引擎**：

1. **L2-A — 平凡 SCC（无环与有界跳数规则）：标准 `DBSP` Z-set 增量电路**
   - **适用范围**：复合属性链（Property Chains）、无环多层业务规则、不相交/函数冲突检测支路（Conflict Detectors）、大等价簇投影物化。
   - **原理**：在严格无环（DAG）拓扑下，Z-set 映射 $R: \text{Tuple} \to \mathbb{Z}$ 的整数支撑路径权重 $w(f)$ 数学严格成立且永不发散。显式插入为 $+1$、删除为 $-1$，连接增量遵循双线性展开 $\Delta(A \bowtie B) = (\Delta A \bowtie B_{\text{prev}}) + (A_{\text{prev}} \bowtie \Delta B) + (\Delta A \bowtie \Delta B)$，仅当 $w'(f) = 0$ 时移除结论，达到理论最优的 $O(\Delta)$ 无回溯维护。
2. **L2-B — 非平凡 SCC（带环递归与传递闭包）：无 Trace 的 `FBF`（Forward/Backward/Forward）增量引擎**
   - **适用范围**：`owl:TransitiveProperty`（股权穿透、供应链上下游、解剖包含）、`owl:SymmetricProperty`、通用带环递归 Datalog。
   - **FBF 三阶段核心机制**（借鉴 Hu, Motik & Horrocks, AAAI'18 / JAIR'22 & RDFox 工业实践）：
     1. **Over-Deletion（受限前向标记）**：当底边删除时，仅沿依赖图向下标记可能受影响的局部候选推导集 $D$；
     2. **Backward Check（局部反向证伪）**：在删除前对 $D$ 中的节点优先执行**局部受限反向搜索**——一旦发现目标事实仍存在一条**完全不经过 $D$** 的外部独立支撑路径，立即将其移出删除集并剪枝下游传播，**天然识别并斩断自支撑幽灵环**；
     3. **Forward Re-derivation（增量正向补全）**：对剩余确已失据的极小集合执行物理删除，并从存活边界增量正向重导，确保最终闭包与全量重算 100% 数学等价，同时**零迭代 Trace 额外内存开销**。

### 2.3 第三层（L3）：Magic Sets 局部推理与 What-If 假说沙盘
- **适用范围**：低频复杂探索规则、带动态参数的即席递归查询，以及 AI Agent 行动前的 **What-If 因果推演（`onto_simulate_hypothesis`）**。
- **机制**：先通过 **Magic Sets（魔法集重写）** 将查询锚点实体转化为自底向上种子约束，仅在局部可达微小子图上执行半朴素求值；What-If 请求携带临时增删集 `OverlayDelta`，在请求级内存沙箱内叠加底层快照并运行 SHACL + 局部推理，即用即焚、零持久化污染。

---

## 3. 代数严密的溯源半环与概率精算体系

为确保置信度评分在经过 `egglog` 代数重排、DBSP 增量合并与多路径推导后**结果完全一致、绝不因共享前提而重复虚高**，`OntoBase v3.0` 将溯源与置信度拆分为「物化严密半环」与「按需精确概率」两层：

### 3.1 物化层：严格满足交换半环公理的默认算子与「可逆证明袋」维护
系统内置三种数学严格满足交换律、结合律与**分配律** $a \otimes (b \oplus c) = (a \otimes b) \oplus (a \otimes c)$ 的半环，可按命名空间或规则配置：
- **Viterbi 概率半环（默认）**：$([0, 1], \max, \times, 0, 1)$ —— 串联路径相乘 $w_{\text{chain}} = w_{\text{rule}} \cdot \prod_i w(f_i)$，并联多路径取最强证据链 $\max_k w_{\text{chain}, k}$；完全免疫共享前提重复计分，且与代数重写严格兼容；
- **Gödel 模糊逻辑半环**：$([0, 1], \max, \min, 0, 1)$ —— 适用于医疗/工业规则木桶短板评估；
- **Tropical 代价半环**：$(\mathbb{R}^+ \cup \{\infty\}, \min, +, \infty, 0)$ —— 适用于负对数似然、最短路径风险传播与最小代价推理。

> **关键数学设计（解决 $\max / \min$ 幂等算子在删除时不可逆的问题）**：  
> Viterbi/Gödel/Tropical 中的 $\max$ 或 $\min$ 均不构成阿贝尔群。因此，L2 增量内部状态为每条推导事实统一维护紧凑的 **可逆计数证明袋（Counted Proof Bag / 有序分值多重集）**，删除某分支时直接按计数扣减；仅将极值（$\max / \min$）投影写入面向查询的 `Inferred` 读视图，从而与 §4.1 的权限单项式多重集复用同一套增量可逆状态结构。

### 3.2 按需精算层：Top-$k$ Proofs + WMC 精确概率融合（借鉴 Rust `Scallop`）
当高合规分析或 `EXPLAIN REASONING WITH EXACT_PROB` 需要融合多条**存在公共前提**的证据链综合概率时：
1. 推理引擎输出每条结论的 **Top-$k$ 最小推导证明集（Top-$k$ Proofs DAG，默认 $k = 8$）**，每个节点精确指向原始 `Stated` 事实 `FactId`；
2. 查询尾部的轻量 **WMC（Weighted Model Counting，基于紧凑 SDD 知识编译）** 算子将证明布尔公式去重编译后计算精确边缘概率，杜绝共享同一前提导致的重复计分。

---

## 4. 非吸收增量权限与 Inference-Proof 访问控制

### 4.1 解决「吸收律与增量减法冲突」并废除 `32-bit SecMask`
- **增量态严禁提前吸收**：在 L2 物化状态内部，推导事实的权限血缘维护为**带整数计数的标签单项式多重集（Counted Monomial Bag）**，严格保持阿贝尔群可减性——删除某条前提分支时只需对应单项式计数减 1，若归零则自然暴露仍存活的其余权限路径，绝不发生误拒或残留越权。
- **读视图延迟吸收化简**：仅在构建面向查询加速的只读投影索引时，应用吸收律 $A \oplus (A \otimes B) = A$ 生成极简最小授权析取范式（Minimal Access Monomials），兼顾数学正确性与纳秒级读过滤。
- **可扩展权限边界（`SecurityEvaluator` Trait）**：
  - 开源核心默认内置 `Namespace` 逻辑隔离 + **可变长 `PolicyTagSet`**（打破 32 个标签硬上限），开箱支持行/边/推导结论级密级裁剪；
  - 所有读路径（图扫描、`PPR/PCST` 与向量检索）均强制遵循 **Inference-Proof 契约**：仅当某条推导结论存在至少一条**全部底层前提均通过 `SecurityEvaluator` 授权**的证明分支时才对外可见，彻底封堵多跳推理越权侧信道，并允许下游插件按需接入更复杂的细粒度访问控制引擎。

---

## 5. 次协调冲突隔离、预算熔断与自适应可逆 `owl:sameAs`

### 5.1 次协调冲突隔离（Paraconsistent Quarantine）
- 将 `owl:disjointWith` 与 `owl:FunctionalProperty` 编译为 DBSP 专门的 **Conflict Detector Stream**。
- 发生多源事实矛盾 $(f_1, f_2)$ 时，绝不触发经典逻辑「爆炸原理」拖垮全库，而是写入结构化诊断表 `_sys_conflicts(entity, rule_id, conflicting_facts, epoch)`，并按命名空间策略执行：`QUARANTINE_BOTH`（局部冻结阻断下游传染）、`PREFER_HIGHER_CONFIDENCE` 或 `PREFER_LATEST_VALID`。

### 5.2 三级推理防爆熔断器（Reasoning Budget Guard）
1. **静态编译期门禁**：拒绝存在量词无限造新节点（Value Invention）与未分层否定环；
2. **微批运行期硬配额**：单批衍生上限（默认 $5 \times 10^6$ 条）、最大递归深度（默认 $128$）、最低置信度截断阈值（如 $w < 0.05$）；
3. **规则级熔断隔离**：触发熔断仅将病态规则置为 `SUSPENDED` 并回滚其增量，其余规则与在线读写零波及。

### 5.3 自适应可逆实体对齐（解决大等价簇读扇出陷阱）
- `Stated` 区始终完整保留源实体 `A`、`B` 原始事实不变，合并仅写入受版本管理的 `(A, owl:sameAs, B)`；
- **小等价簇（$|E| \le 8$）**：采用**读时别名展开（Query-Time Alias Expansion）**，零额外存储写入；
- **大等价簇（$|E| > 8$）**：由 L2 增量引擎自动在 `Inferred` 区物化一份挂在最小代表元 `CanonicalId` 下的**逻辑融合投影视图**，读取路径只需单次点查代表元，消除扇出风暴；
- **一键无损拆分（Zero-Loss Unmerge）**：撤销 `(A, owl:sameAs, B)` 时，增量引擎精准回缩跨实体推导事实与融合投影视图，`Stated` 原始数据 100% 毫发无损。

---

## 6. 推理调度插件接口（`ReasoningScheduler` Trait）

开源核心默认提供**进程内独立异步推理线程池**（与查询线程池物理隔离、优先采用低内存 FBF 策略），并通过 `ReasoningScheduler` Trait 将提交差分、等待语义水位线（`wait_entailed`）与生成证明 DAG（`explain_fact`）与底层调度拓扑解耦，便于按需接入自定义分布式或独立推理计算节点。
