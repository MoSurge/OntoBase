# 双层查询编译、核心算法矩阵、Zero-Disk 集群治理与评测规范

本文档系统阐述 `OntoBase v3.0` 在查询编译、多路图连接、可达性判定与热点打散上的核心算法矩阵（重点修正在线 `egglog` 编译延迟失控风险），明确 **Zero-Disk 云原生集群运维隔离架构**，并确立 **Evaluation-First 四维可复现评测标准**。

---

## 1. 双层查询编译器与核心算法矩阵（兼顾 OLTP 低延迟与 OLAP 全局最优）

### 1.1 修正 `egglog` 在线编译爆炸风险：双层编译路由
等价饱和（Equality Saturation，`egglog`）在消除本体公理展开、连接重排与下推规则间的 Phase-Ordering 方面效果卓越，但面对多表交换律/结合律时极易触发 E-Graph 节点爆炸与百毫秒级编译抖动。`OntoBase v3.0` 强制采用**双层编译架构**：
1. **OLTP / Agent 高频快路径（亚毫秒编译，零 E-Graph 开销）**：
   - 对参数化查询模板、点查、单/双跳邻域展开及 `Native MCP` 标准工具调用，直接命中 **Prepared Plan Cache** + 轻量确定性规则重写器（OWL 2 QL 位图展开 + `Magic Sets` 模板），编译延迟严格锁定在 $< 100\,\mu\text{s}$。
2. **OLAP / 复杂多跳探索路径（预算受限 `egglog`）**：
   - 针对复杂多跳图模式匹配、跨 OBDA 联邦下推与深度分析查询，启动带**双重硬预算（如最大 10,000 e-nodes 或 5ms 超时截断）**的 `egglog` 等价饱和优化器；一旦触及预算立即停止饱和并触发代价模型贪心提取最优物理计划，确保最坏情况编译延迟绝对可控。

### 1.2 核心算法与数学模型矩阵

| 系统核心瓶颈 | 传统实现痛点 | OntoBase v3.0 引入的核心算法 | 确定性边界与收益 |
|---|---|---|---|
| **1. 多路星型 / 环状图模式连接** | 二元 Hash Join 在三角/环状查询中产生超平方级中间爆炸 | **Free Join（SIGMOD'23 统一连接框架）** | 100% 精确；高扇出切前缀求交（WCOJ），低冲突切向量化批量哈希探测 |
| **2. 复杂多跳基数估计（CBO）** | 独立性假设在 4 跳以上图连接中误差高达 $10^3\times \sim 10^5\times$ | **Characteristic Sets + Count-Min 草图 + 预算受限 Wander Join 采样** | 仅用于选计划（不影响正确性）；OLAP 优化期 $< 1\text{ms}$ 随机游走获无偏基数 |
| **3. 超大规模类/拓扑 DAG 可达性** | 递归 BFS 随机 IO 重；传递闭包矩阵占 $O(V^2)$ 内存 | **Tree-Cover Interval + 2-Hop 跨边编码（`ArcSwap` 内存常驻）** | 100% 精确；树主干 $O(1)$ 区间判定，跨边 2-Hop 加速，百万节点数十纳秒 |
| **4. 递归查询裁剪与假说推演** | 半朴素求值为单点查询推导全图闭包 | **Magic Sets + 半朴素局部不动点 + `OverlayDelta`** | 100% 精确；将绑定常量转为种子过滤，提速 $10\times \sim 1000\times$ |
| **5. 带环增量推理维护** | 单层计数留幽灵环；嵌套流 Trace 内存膨胀 $5\times \sim 10\times$ | **无环 `DBSP` Z-set + 带环 `FBF`（RDFox 同款无 Trace 算法）** | 100% 精确；杜绝幽灵环，单机低内存稳定运行 |
| **6. 纯 Rust 过滤向量与多模态检索** | PQ 漂移；HNSW 过滤断连；单向量丢 PDF 细节 | **Extended RaBitQ（1–9 bit）+ 原生 `ACORN-1` + `MUVERA` + `MRL`** | 显式 ANN；免训练、低 NVMe 精排读放大、高过滤召回 $0.985+$ |
| **7. Agent 预算受限上下文组装** | 死板 k-hop 撑爆上下文窗口或语义割裂 | **CSR 原生 `HippoRAG 2`（PPR）+ `G-Retriever`（PCST）** | 在硬 Token 预算内求解全局关联度最高、连通的最小语义子图 |
| **8. 词典随机解压与列存压缩** | 块压缩无法单点读；Parquet 随机读慢 | **`FSST`（单条微秒解压）+ `Vortex`（内置 `ALP` / `FastLanes` 级联）** | 100% 无损；压缩率 $3\times \sim 40\times$，随机访问较 Parquet 提速 $100\times$ |

> *远期可选优化备注*：`PGM-Index`（分段几何学习型块内索引）在 V1–V2 阶段不作为核心瓶颈，先采用成熟稳健的 Prefix-Compressed SST Block 索引；待超百亿单节点实测块索引内存占比 $> 15\%$ 时再按需引入。

---

## 2. 幂律超级节点治理与数据亲和放置

### 2.1 三级语义亲和数据放置（兼顾单机局部性与云端零盘弹性）
1. **全局常驻 TBox / RBox / FSST 字典层**：全节点只读内存缓存（`ArcSwap`），概念展开、属性类型判断与短串解析零网络 RPC。
2. **主语与聚合根亲和共置（`@colocateVia` 不可变路由前缀）**：
   - 如 `01` 文档规范，实体 64-bit `EntityId` 中间 16-bit 仅绑定不可变的租户/聚合根路由前缀（如 `:OrderItem` 继承 `:Order` 的路由前缀），**绝不绑定可变本体类**；
   - 同一业务聚合子树在热 KV（`Fjall` / `SlateDB`）和不可变统一段中物理相邻，单跳详情组装、SHACL 本地校验与段内向量检索 $100\%$ 无跨分区 Shuffle。
3. **跨分区双向边维护（商业集群版）**：
   - 基于 Zero-Disk 对象存储分区模型，写入端在源分区 `SlateDB` 事务落盘时，同步在同事务内写入轻量 `Outbox` 增量记录，由无状态异步索引器毫秒级投递至目标分区更新 `CF_OSP`（支持按请求水位线等待因果一致）；需要严格跨分区原子写的高合规交易可通过控制面乐观时间戳协调实现。

### 2.2 超级节点（Supernode）热点打散与双向翻转
针对入度达百万至上亿的超级节点（如 `:China`、顶层通用分类、核心清算机构）：
1. **自适应入边盐化分片（Salted Inbound Indexing）**：监测到 `(O, P)` 入度超过阈值（默认 $50,000$）时，在控制面标记为 `SaltedSupernode`，逆向键自动前置 1 字节盐值 `[FactKind | Salt = Hash(S) % K | O | S | P | ~ValidStart | ~CommitEpoch]`，均匀打散至 $K \in [16, 64]$ 个写入桶并行承接；对于纯存在性分类边（如 `rdf:type`），直接下沉为段级 `RoaringBitmap` 位图，彻底消除超级节点单点写打爆；
2. **度数感知双向搜索翻转（Degree-Aware Hub-Skipping）**：`Free Join`、最短路与 `PPR` 游走算子读取段头度数摘要，一旦识别桥接节点为超级节点，自动放弃展开其千万级入边，翻转为从低度数候选侧发起正向 `CF_SPO` / CSR 点查，或按度数归一化阻尼防止 `PPR` 概率质量被超级节点黑洞吸干。

---

## 3. Zero-Disk 云原生商业集群治理、隔离与一致契约

### 3.1 四类工作负载物理隔离（依托存算分离，无需复制多份数据）
与传统 Shared-Nothing 集群必须用 Raft Learner 拷贝全量数据来隔离负载不同，商业集群版基于 **S3/对象存储单一事实源 + 本地 NVMe 弹性缓存**，实现极低成本的算力物理隔离：
1. **在线读写与热事务池（Hot Writers & Online Readers）**：独立 Tokio 运行时与高 IOPS NVMe 写穿缓存，按 `RoutePrefix` 单写分区（`OpenRaft` Fencing Token + S3 `If-None-Match` 防脑裂），通过 **5–20ms 自适应 Group Commit** 摊销对象存储 API 成本（低延迟 SLA 档可选 **S3 Express One Zone / 轻量 NVMe WAL 层**将写提交压至 $<5\text{ms}$），专责低延迟点查、同步 SHACL 校验与高并发 Agent MCP 检索。
2. **独立 IVM 推理集群（Elastic Reasoner Pool）**：订阅对象存储增量日志异步推进 `DBSP + FBF` 闭包水位线，内置流式背压削峰与 Per-Tenant 推理配额，大批量灌库或规则重算**绝不反向阻塞在线业务**。
3. **AI 写入与重嵌入池（Ingestion & Re-embedding Pool）**：独立承载受限解码批量抽取、实体消歧、记忆巩固与 Embedding 模型零停机灰度 Re-embedding。
4. **弹性分析计算池（Stateless Analytics Pool）**：基于 K8s HPA / KEDA 秒级弹性扩缩容（支持冷租户 **Scale-to-Zero**），直连 `Vortex` / `Iceberg v3` 冷湖执行全图统计、深度多跳分析与外部 OBDA/TSDB 联邦，受 DataFusion `FairSpillPool` 严格限制单查询内存防 OOM。

### 3.2 三级可调语义一致性契约（Tunable Entailment Consistency）
客户端可按业务场景在会话或单次请求头灵活指定一致性等级：
- **`EVENTUAL_SNAPSHOT`（默认高吞吐）**：直读当前已完成增量物化的最新一致语义快照水位线 `EntailedWatermark`，零等待；
- **`READ_MY_WRITES_ENTAILED`（因果推理一致，Agent 推荐）**：携带刚写入返回的 `CommitEpoch`，网关轻量挂起等待 `EntailedWatermark >= CommitEpoch`（常规微批 $10 \sim 50\text{ms}$）后执行，确保刚写入事实触发的多跳推导立即可见；
- **`STRICT_INLINE_DELTA`（高合规强实时）**：读取已提交快照的同时，将尚未合入物化层的极小近期增量在查询算子内做即时内存差分合并（On-the-fly Overlay），实现零等待严格最新推理视图。

### 3.3 全链路可观测性与商业容灾
- **语义级指标（OpenTelemetry + Prometheus）**：除 QPS、延迟、对象存储缓存命中率外，原生暴露**各规则微批耗时、DBSP vs FBF 触发占比、推导膨胀系数（Inferred/Stated Ratio）、语义水位线滞后（Entailment Lag ms）、冲突隔离队列长度、段墓碑率与 PCST Token 压缩比**。
- **高可用与 PITR**：控制面 `OpenRaft` 跨 3-AZ 部署；数据段与 `Iceberg` 快照持久落盘于多 AZ 对象存储，天然支持任意时间点恢复（PITR），单 AZ 故障秒级切换无状态计算节点且零数据丢失（RPO = 0，RTO < 5s）。

---

## 4. Evaluation-First 四维可复现评测规范（杜绝空头性能声明）

吸取竞品「无脚本、无版本、估值对比」的反面教训，`OntoBase` 在仓库 `benches/` 目录从 Phase 0 起内置全自动、可一键复现的四维评测基线，并随每次 Release 公开硬件配置、数据规模与完整分位数（P50 / P95 / P99）：

1. **维度一：本体推理正确性与带环删改压测**
   - 标准数据集：LUBM-100 / UOBM / WatDiv（10M ~ 1B 三元组）；
   - **必测专项（验证 P0 纠偏）**：自建**高环密度股权/供应链动态删改基准**（持续混合插入与删除环上关键根边），逐批与全量重算结果做 $100\%$ 集合一致性校验，横向对比 RDFox / Feldera 的删除延迟与内存峰值。
2. **维度二：神经符号高过滤召回与多模态检索基准**
   - 扫描过滤选择率 $\sigma \in \{0.1\%, 0.5\%, 1\%, 5\%, 10\%, 25\%, 50\%\}$，绘制 `Recall@10 vs QPS vs 内存占用` 帕累托曲线（对比 1-bit / 2-bit / 4-bit Extended RaBitQ + ACORN-1 与 Qdrant / LanceDB）；
   - 多模态 PDF 表格/图表数据集（ViDoRe）验证 MUVERA + ColPali 召回精度与延迟。
3. **维度三：AI Agent 端到端 Grounded QA 与幻觉评测**
   - 在多跳推理基准（MuSiQue / 2WikiMultiHopQA）及双时态记忆基准（LongMemEval）上，在**相同 Token 预算**下对比：纯 Vector RAG vs 普通 k-hop GraphRAG vs OntoBase（`PPR + PCST + 本体推理 + 双时态失效`）的准确率、幻觉率与溯源可解释性。
4. **维度四：正确性与混沌容灾测试**
   - 跨模态 MVCC 并发删改无幽灵节点校验、ReBAC 推理越权渗透测试套件、以及商业版节点 `kill -9` / 对象存储延迟注入下的线性快照一致性检验。
