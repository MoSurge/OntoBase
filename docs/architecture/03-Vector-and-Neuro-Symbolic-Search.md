# 纯 Rust 神经符号向量存储与多模态检索引擎

本文档阐述 `OntoBase v3.0` 的原生向量与全文检索引擎设计：如何通过**纯 Rust 自研图索引内核**彻底解决 `usearch` 黑盒无法深度织入过滤游走的矛盾，并引入 2024–2026 前沿算法 **`Extended RaBitQ (1–9 bit)`、`ACORN-1`、`MUVERA` 多向量编码与 `MRL` 变长截断**，实现事务强一致、高过滤召回、低 NVMe 读放大且支持模型零停机演进的神经符号检索。

---

## 1. 原生内建神经符号引擎的核心价值

1. **填平自然语言与精确符号间的「语义锚定鸿沟」**：将非结构化提问、文档切片、视觉图表微秒级锚定到精确 `TBox / ABox` 节点，无缝移交下游确定性推理与 CSR 图游走。
2. **根除外挂向量库双写顽疾**：
   - 共享不可变统一段（Immutable Unified Segment）的 `LocalOrdinal (u32)` 与 `SegmentAliveBitmap(Epoch)`，实现跨图/全文/向量的**原子 MVCC 快照隔离**，零幽灵节点；
   - 将本体子类展开位图（`SubClassBitmap`）与实时权限掩码直接下推至图游走内部，彻底消除「外挂向量库先 Top-K 再过滤导致零结果坍塌」或「跨网传输百万 ID 列表」的性能灾难。

---

## 2. 四类原生向量模态（聚焦高 ROI 工业刚需）

在 `TBox` 数据属性定义中原生支持 `@embedding`、多模型版本与距离度量声明：

| 向量类型 | 物理编码与索引 | 距离度量 | 典型本体与 AI Agent 场景 |
|---|---|---|---|
| **`DenseVector<D>`** | 原始 `bf16/f32` + 内存 **Extended RaBitQ（1–9 bit 自适应）** + 可选 **MRL 前缀截断** | Cosine / L2 / Inner Product | 概念定义对齐、实体摘要、Agent 情景/语义记忆检索 |
| **`MultiVector<K, D>`** *(v3.0 新增)* | **MUVERA（Fixed Dimensional Encoding）** 降维索引 + 段内原始 Token/Patch 精排块 | **MaxSim / Chamfer**（ColBERT / ColPali） | **企业多模态复杂 PDF / 含图表研报 / 细粒度段落检索**，单索引直接完成细粒度召回 |
| **`SparseVector`** | 基于 `Tantivy` 扩展的倒排稀疏索引 `(TokenId: u32, Weight: f16)` | Sparse Dot Product (SPLADE / BGE-M3 / BM25) | 药典编号、法规条文号、工业零件型号与专有名词精确匹配 |
| **`BinaryVector<B>`** | 定长位数组 `u64[B/64]`（AVX-512 `VPOPCNTDQ` / ARM `CNT` 加速） | Hamming / **Tanimoto (Jaccard)** | 生物医药分子指纹筛查（原生 Tanimoto 避免误用汉明距离） |

> *远期可选演进备注*：原 v2.1 规划的 `BoxEmbedding<D>`（几何超矩形包含嵌入）因工业界大规模生产 ROI 尚待验证，移至远期研究路线，v3.0 优先将研发资源集中于工业界刚需的 `MUVERA` 多向量多模态检索与 `Extended RaBitQ`。

---

## 3. 纯 Rust 统一分级存储与四大 2024–2026 SOTA 核心技术

v3.0 **正式放弃 C++ `usearch` 黑盒 FFI 包装**（解决黑盒无法注入二跳谓词穿透与跨语言编译维护负担问题），采用**全纯 Rust 可定制导航图内核**（与 `ontobase-segment` 不可变段深度融合）：

```mermaid
flowchart TB
    WRITE["增量实体 / Passage / 多模态写入"] --> L0["L0 活跃内存写入缓冲区\n纯 Rust 轻量动态图 / 线性 SIMD 缓冲 + 段级 MVCC 位图"]
    L0 -- "后台 Flush / Compaction (免训练极速量化)" --> L1["L1 不可变统一段 (OSS: 本地 NVMe | ENT: S3 + NVMe 缓存)\n内存常驻: 纯 Rust Vamana/HNSW 导航拓扑 + Extended RaBitQ (1~9 bit) 量化码\n按需精排: io_uring 合并异步读原始 bf16/f32 或 MultiVector Patch 块"]
    L1 -- "冷数据生命周期归档" --> L2["L2 对象存储开放冷湖 (S3 / MinIO)\nApache Iceberg v3 数据表 + Puffin 向量分区量化侧车"]
```

### 3.1 `Extended RaBitQ`（SIGMOD'24 → SIGMOD'25 / ICML'26，1–9 bit 弹性量化）
- 传统乘积量化（PQ）依赖 K-Means 码本训练，在流式分布漂移时精度退化且重训练代价高；而原始 1-bit RaBitQ 在难数据集或极高过滤率下往往需扩大精排候选倍数（如 $M = 4K$），导致 NVMe `io_uring` 随机读 IOPS 放大。
- `OntoBase v3.0` 引入 **Extended RaBitQ**（随机正交旋转 + 理论无偏误差界，**完全免训练**）：
  - 支持按集合弹性配置 **1 bit（32× 内存压缩）至 4 bit（8× 压缩）** 量化位宽；
  - 典型推荐 **2-bit / 4-bit 模式**：结合 `AVX-512` / `NEON` 位指令快速估算距离，将 NVMe 精排候选集从 $4K$ 压降至 $1.5K \sim 2K$，在 Recall@10 $\ge 0.985$ 下显著降低尾延迟与磁盘 IOPS 成本。

### 3.2 原生纯 Rust `ACORN-1` 谓词穿透游走（彻底消除高过滤召回坍塌）
面对典型神经符号查询——*「属于 `:KinaseInhibitor`（展开含 42 个子类）、满足当前用户 ReBAC 权限且无 `:Cardiotoxicity` 推导关系的 Top-20 候选实体」*：
1. 执行引擎在段内先求交生成紧凑掩码：
   $$\text{AllowBitmap} = \text{SegmentAlive}(\text{Epoch}) \land \text{SubClassBitmap} \land \text{AuthAllowedBitmap} \land \neg \text{ExcludedBitmap}$$
2. 计算段内选择率 $\sigma = \frac{|\text{AllowBitmap}|}{N_{\text{segment}}}$，动态路由三条执行路径：
   - **宽松过滤（$\sigma > 25\%$）**：标准内联掩码贪心游走；
   - **中高过滤（$0.8\% \le \sigma \le 25\%$）— 原生 `ACORN-1` 二跳穿透**：在纯 Rust 图遍历循环内，遇到 `AllowBitmap` 为假的中间节点时**零向量距离计算**，直接受控展开其满足 `AllowBitmap` 的二跳邻居维持小世界连通性，彻底防止图断连与召回坍塌；
   - **极窄子类（$\sigma < 0.8\%$ 或命中 $< 2,000$ 实体）**：绕过图索引，直接按 `AllowBitmap` 顺序 SIMD 线性扫描 `Extended RaBitQ` 码块，延迟 $< 200\,\mu\text{s}$ 且召回率恒为 $100\%$。

### 3.3 `MUVERA` 多向量原生检索（解锁 ColBERT / ColPali 多模态企业文档）
- 企业知识库中大量关键事实藏在**多栏 PDF、财务报表、电路图与临床表格**中，单向量 Embedding 极易丢失细节。
- `OntoBase v3.0` 原生集成 Google Research **MUVERA（Multi-Vector Retrieval Algorithm）**：通过 SimHash 空间划分与随机投影将多向量集合（ColBERT Token 向量或 ColPali 图像 Patch 向量）非对称编码为定长单向量 **FDE（Fixed Dimensional Encoding）**，直接复用于上述 `Extended RaBitQ + ACORN-1` 索引执行高速过滤召回，再对 Top-$M$ 候选从不可变段加载原始多向量完成精确 `MaxSim` 重排，延迟相比传统全量 Late-Interaction 降低一个数量级。

### 3.4 `MRL` 变长截断与 Embedding 模型零停机演进（AI 运维刚需）
底座 Embedding 模型每 6~12 个月即会换代升级（维度与语义空间全变）。`OntoBase v3.0` 将模型演进内建为一等公民：
1. **Matryoshka（MRL）前缀截断加速**：对支持 MRL 的现代模型（如 `2048d/1536d`），支持在内存中仅量化索引前 `256d/512d` 做极速粗召回，NVMe 精排时再读全维向量，再省 $3\times \sim 4\times$ 内存；
2. **多版本向量槽共存（OSS & ENT）**：同一 `@embedding` 属性支持同时挂载 `model_v1` 与 `model_v2` 两个命名向量索引，绑定各自模型签名（`model_id + dim + normalize`）；
3. **零停机灰度 Re-embedding 管线（商业集群版）**：升级模型时，后台无状态 Worker 按不可变段流式调用新模型生成 `model_v2` 向量段，支持双路检索质量比对（Shadow Eval），达标后原子切换默认读版本并异步 GC 回收旧版向量块，**全程零停机、零检索中断**。

---

## 4. DataFusion 算子内联与向 CSR 图游走的无缝衔接

`SemanticHybridScanExec` 作为 DataFusion 原生物理算子，支持三路融合打分（RRF 无参融合或可调加权融合）及可选轻量 `ort` (ONNX Runtime) Cross-Encoder 精排：

$$\text{HybridScore}(x) = \alpha \cdot \widetilde{S}_{\text{dense/MUVERA}}(x, q) + \beta \cdot \widetilde{S}_{\text{sparse/BM25}}(x, q) + \gamma \cdot w_{\text{provenance}}(x)$$

其产出的带分 `(EntityId / PassageId, Score)` 种子流不经跨进程序列化，直接以零拷贝 Arrow 批流形态送入同段内的 **CSR 个性化游走（HippoRAG 2 PPR）**、**PCST 子图裁剪** 或 **`Free Join` 符号推理算子**，在单条执行计划内完成端到端神经符号推理。
