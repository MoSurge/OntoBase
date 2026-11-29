# 本体六元模型与双格式收束物理存储规范

本文档定义 `OntoBase v3.0` 对本体组成要素的形式化抽象、零矛盾的全局物理编码规范、双时态与动态对象的存储布局，以及「热事务/不可变统一段 + 开放列存」的**双格式极简收束架构**（核心段格式与上层引擎完全后端无关，通过 `StorageBackend` Trait 解耦底层持久化实现）。

---

## 1. 面向 AI 时代与高合规场景的「本体六元组成模型」

经典描述逻辑将本体划分为 `TBox + RBox + ABox`，在现代生产与 AI Agent 场景下缺失三块核心支柱：**闭合世界脏数据拦截、多模态神经语义锚定、受控业务行动封装**。`OntoBase` 将元模型形式化为完备六元组 $\mathcal{O} = \langle \mathcal{T}, \mathcal{R}, \mathcal{C}, \mathcal{A}, \mathcal{A}^+, \mathcal{K} \rangle$：

### 1.1 $\mathcal{T}$ — `TBox`（术语、概念层次与语义模式层）
- **核心要素**：概念类（`Class`）、类继承偏序（`rdfs:subClassOf`）、不相交类（`owl:disjointWith`）、对象属性（`ObjectProperty`）、数据属性（`DatatypeProperty`，含显式物理类型、`@embedding`、`@bitemporal` 与 `@stream_bridge` 修饰符）、定义域与值域（`Domain / Range`）。
- **驻留方式**：按 `SchemaEpoch` 不可变版本化持久化，运行期以内存锁定镜像（`ArcSwap<ImmutableTBoxSnapshot>`）零锁直读，支持多租户隔离（通过 `TenantId` 键边界与 `CatalogControlPlane` Trait 抽象）。

### 1.2 $\mathcal{R}$ — `RBox`（角色特征与分层规则层）
- **核心要素**：传递属性（`Transitive`）、对称/非对称属性（`Symmetric / Asymmetric`）、逆属性（`inverseOf`）、函数/逆函数属性（`Functional / InverseFunctional`）、复合角色链（`owl:propertyChainAxiom`）及带分层否定的安全 Datalog 规则。
- **可计算安全边界**：严格锚定 W3C **OWL 2 QL / RL** 与分层安全 Datalog（头部变量受正向体约束、否定与聚合禁止跨强连通递归环），不承诺不可判定的完整 OWL Full。编译器自动区分**无环规则**与**带环递归规则**并分流至对应增量引擎（见 [02-Hybrid-Reasoning-and-Provenance.md](./02-Hybrid-Reasoning-and-Provenance.md)）。

### 1.3 $\mathcal{C}$ — `CBox`（闭合世界完整性约束与受限解码契约层）
- **核心要素**：对齐 **W3C SHACL（Shapes Constraint Language）**，定义属性基数、值域区间、正则、枚举与路径闭合约束。
- **双重用途**：
  1. **写入事务前增量校验**：在候选事务视图上执行局部邻域校验，违例即回滚并返回结构化诊断；
  2. **AI 写入受限解码源**：`TBox + CBox` 可一键编译导出为 EBNF / JSON Schema，直接喂给 **XGrammar / LLGuidance** 约束 LLM 抽取，保证非结构化文本入库 100% 合规。

### 1.4 $\mathcal{A}$ — `ABox`（双时态高阶断言实例层）
- **统一模型（RDF 1.2 Triple Terms / LPG 融合）**：
  $$e = (\text{FactKind}, s, p, o, \text{FactId}, \tau_{\text{valid}}, \tau_{\text{tx}}, w_{\text{conf}}, \mathcal{P}_{\text{sec}}, \text{PropsRef})$$
  - `FactKind`：`0x00` 显式录入事实（`Stated`），`0x01` 规则衍生事实（`Inferred`）；
  - `FactId`：全局唯一 64-bit 引用边标识，可直接作为另一条高阶断言的主语或宾语，零膨胀表达来源、研判者、Agent 会话归属等元断言；
  - $\tau_{\text{valid}} = [t_{\text{start}}, t_{\text{end}})$：业务有效时间区间；$\tau_{\text{tx}}$：MVCC 事务提交快照纪元；
  - $w_{\text{conf}} \in [0, 1]$：确定性评分（`f16` 半精度）；
  - $\mathcal{P}_{\text{sec}}$：可扩展权限策略引用（废除 32-bit 固定掩码，默认指向可变长 `PolicyTagSet`，并通过 `SecurityEvaluator` Trait 支持自定义策略扩展）。

### 1.5 $\mathcal{A}^+$ — 多模态向量与全文语义锚点层
- 挂载在概念、实体、高阶边或文档段落（Passage）上的稠密向量、多向量（ColBERT / ColPali 经 MUVERA 编码）、稀疏词汇向量、二值指纹与全文索引，支持 **Multi-Model Embedding 版本共存**。详见 [03-Vector-and-Neuro-Symbolic-Search.md](./03-Vector-and-Neuro-Symbolic-Search.md)。

### 1.6 $\mathcal{K}$ — `KBox`（分级风险动力学行动层）
- 封装本体前置条件（SHACL / 逻辑断言）、输入契约、幂等键、风险等级（`READ_ONLY` / `AUTO_COMMIT` / `HITL_APPROVAL_REQUIRED`）与确定性 `Wasmtime` 变迁逻辑，通过 `ActionRuntime` Trait 支持扩展，作为业务系统与 AI Agent 变更世界状态的唯一受控入口。

---

## 2. 零矛盾物理编码规范（`ontobase-id`）

v3.0 彻底统一全系统的位宽与保序约定，消除谓词位宽冲突、消除可变类前缀污染，并保证 `i64 / f64 / Decimal128` 零词典保序扫描：

### 2.1 实体与节点标识：`64-bit EntityId`（大端序 `u64`）
```text
 63      56 55                  40 39                                       0
+----------+----------------------+------------------------------------------+
| TypeTag  | Immutable RoutePfx   |             Local Sequence               |
| (8 bits) |      (16 bits)       |                (40 bits)                 |
+----------+----------------------+------------------------------------------+
```
- **`0x01` — TBox 概念类/形状 ID**：高 16 位为 `NamespaceId`，低 40 位为概念序号，内存直查。
- **`0x02` — 常规实体 IRI（`NamedNode`）**：中间 16 位 **仅编码不可变的租户 / 分区 / `@colocateVia` 聚合根路由前缀**，**严禁将可变的 Ontology Class 编入实体主键**（避免多重继承或运行期动态赋类导致前缀失效或外键改写）。单前缀容量 $1.09 \times 10^{12}$。
- **`0x03` — 高阶引用事实 ID（`FactId`）**：中间 16 位为生成分区组号，低 40 位为单调序号，$O(1)$ 高阶断言定位。

### 2.2 谓词标识：`32-bit PredId`（全系统统一 `4 Bytes`）
- 无论在 `TBox`、热层 `CF_SPO/POS/OSP` 键布局、还是 `PropsRef` 符号槽中，谓词 ID 均严格统一为 **`u32`（4 字节）**（支持超过 42 亿个独立属性定义），相比 `8B` 每条三元组索引键节省 4 字节。

### 2.3 宾语与字面量：`Order-Preserving Typed Value`（保序定长 + FSST 词典）
为确保金融金额、科学浮点与时间戳在有序存储中原生支持字节级 `memcmp` 范围查询，宾语槽采用带 1 字节类型前缀的保序编码（详细字节规范见 [ADR-006](../adr/ADR-006-Sprint1-Encoding-and-Federation-Contract.md)）：
1. **节点引用（`0x01..0x03`）**：直接内联 8 字节 `EntityId`。
2. **全精度保序标量（零词典回表）**：
   - `0x10 InlineInt64`（9B）：`i64` 翻转最高符号位后大端编码，负数天然排在正数前；
   - `0x11 InlineFloat64`（9B）：`-0.0` 归正零、所有 `NaN` 归单一正安静 NaN（`0x7ff8_0000_0000_0000`），非负翻转符号位、负数按位取反，100% 字节保序；
   - `0x12 InlineTimestampNs`（9B）：带符号纳秒级 UTC 时间戳保序编码；
   - `0x13 InlineDecimal128`（17B）：每谓词固定尺度 `Decimal(38, S)`（默认 `S = 18`）精缩放 `i128` 翻转符号位大端编码，与 Arrow `Decimal128` 对齐；
   - `0x14 InlineBool`（2B）。
3. **短字符串内联（`0x20 InlineShortStr`，固定 8B，严格保持字典序）**：采用单一 Tag `0x20` + 7 字节右补 `0x00` 的 UTF-8 原文字节（不含 `\0` 且 `len <= 7B`），确保 `"aa"` 严格排在 `"z"` 之前；含 `\0` 或 `len > 7B` 字符串统一回退至 `0x30`。
4. **长字符串 / 长 URI（`0x30 DictRef`，9B）**：
   - 写入时计算 `BLAKE3-128` 幂等去重映射为 `u64` 词典 ID；
   - 正向存储（`ID -> String`）支持 V0 原始直通与 V1 **FSST（Fast Static Symbol Table）** 编码，支持**单条 URI 微秒级随机独立解压**，兼顾 $3\times \sim 5\times$ 压缩率。

---

## 3. 双格式极简收束存储架构

为避免多模库常见的「每加一种模态就引入一套独立格式、MVCC/GC/备份写多遍」的工程复杂性，`OntoBase v3.0` 将全系统底层持久化收束为 **两套统一物理格式**，并通过 `StorageBackend` Trait 抽象底层存储介质：

```mermaid
flowchart TB
    WRITE["事务写入 / 批量导入 / AI 抽取"] --> ENGINE["StorageBackend Trait 统一写入层"]

    subgraph FMT1["格式一：热事务 KV + 不可变统一段 (OLTP & 图/向量检索)"]
        KV["热写缓冲 LSM-KV (默认本地实现: Fjall)\n按 (Tenant, Branch, FactKind, S/P/O, ~ValidStart, ~CommitEpoch) 聚簇"]
        SEG["不可变统一段 (Immutable Unified Segment, 内容寻址 .oseg 文件)\n段内局部连续 LocalOrdinal (u32) 绑定全模态:\n- 双向 mmap CSR 拓扑邻接表 (Free Join / PPR / PCST)\n- 纯 Rust Extended RaBitQ + ACORN + MUVERA 向量块 (64B 对齐)\n- Tantivy 全文/稀疏倒排块\n- 段级 RoaringBitmap MVCC 存活掩码"]
    end

    subgraph FMT2["格式二：统一列存与开放表格式 (OLAP & 温冷归档)"]
        VORTEX["内部温列存: Rust 原生 Vortex 列块\n内置 ALP / FSST / FastLanes 级联压缩\n(承载轻度时序块 & 动态对象宽表，随机读快 100x)"]
        ICEBERG["外部开放冷湖: Apache Iceberg v3\n- Variant 自动列裂变对象表 (覆盖率 >= 5% 晋升强类型列)\n- Stated & Inferred 语义快照表 + Puffin 侧车索引"]
    end

    ENGINE --> KV
    KV -- "后台 Flush / Compaction 构建不可变段" --> SEG
    KV -- "动态属性特征集聚簇 & 轻时序归档" --> VORTEX
    SEG -- "冷段生命周期归档" --> ICEBERG
    VORTEX -- "标准开放格式导出 / 湖仓协同" --> ICEBERG
```

### 3.1 格式一：双时态热 KV 与「段级 Ordinal」不可变统一段

#### 1. 双时态有序置换键布局
在热 LSM-KV 中，三个核心键族均前置 `TenantId(2B) | BranchId(8B)` 隔离前缀，并将 **`~ValidStart`（公式 `!((ts.0 as u64) ^ (1u64 << 63))`）正式纳入主键**：

- **`CF_SPO`**（主存储，同主语物理连续聚簇，单次 Prefix Seek 读全对象，单属性更新零整包写放大）：
  - `Key = [Scope(10B) | FactKind(1B) | S(8B) | P(4B) | O_Encoded(var) | ~ValidStart(8B) | ~CommitEpoch(8B)]`
  - `Val = [FactId(8B) | ValidEnd(8B) | Confidence(2B) | TrustTier(1B) | PolicySlot | Flags(1B) | PropsRef(8B)]`
- **`CF_POS`**（**仅对声明或标记的索引谓词按需构建**，避免动态扩展属性写放大）：
  - `Key = [Scope(10B) | FactKind(1B) | P(4B) | O_Encoded(var) | S(8B) | ~ValidStart(8B) | ~CommitEpoch(8B)] -> Val = [Posting(17B)]`
- **`CF_OSP`**（入边反向图遍历）：
  - `Key = [Scope(10B) | FactKind(1B) | O_Encoded(var) | S(8B) | P(4B) | ~ValidStart(8B) | ~CommitEpoch(8B)] -> Val = [Posting(17B)]`

> **为什么 `~ValidStart` 必须在主键中？**  
> 在业务双时态与 Agent 长期记忆中，同一三元组 `(S, P, O)` 会反复生效与失效。将 `~ValidStart` 置于 `~CommitEpoch` 之前，既保证点查最新有效状态时高效定位，又**100% 完整保留全部历史有效区间不被覆盖**，并支持高效的 `AS OF VALID TIME` 区间回溯。

#### 2. 非推理嵌套扩展槽（`PropsRef`）
对于无需参与规则推导的嵌套扩展载荷，写入分支内不可变二进制属性块：字段键名按升序 `32-bit PredId` 目录组织，支持 $O(\log K)$ 二分直读单个字段与零拷贝切片。

#### 3. 不可变统一段、「段级 `LocalOrdinal`」与跨段图遍历融合
后台 Compaction 将冻结的热数据批次封存为内容寻址的 **Immutable Unified Segment**（本地独立 `.oseg` 文件，按 8B/64B 严格对齐，支持只读 `mmap` 映射）：
- **段内局部连续 `LocalOrdinal (u32)`**：同一不可变段内的存活实体与 Passage 节点分配连续 `u32` 序号，供段内 `Extended RaBitQ/ACORN` 向量图与 `Tantivy` 倒排索引共享；
- **跨段图遍历与 L0 实时邻接叠加**：
  1. 每个不可变段内置有序 `NodeId <-> LocalOrdinal` 映射表，双向 `mmap CSR` 邻接边使用最高位区分「段内边（31-bit `LocalOrdinal`）」与「跨段边（31-bit 索引跨段目标表取回全局 64-bit `NodeId`）」，确保多跳 `Free Join`、`PPR` 与 `PCST` 无缝跨段游走；
  2. 通过 **Leveled Tiered Compaction** 将活跃只读段数量收敛在 $K \le 8$ 以内；
  3. 针对刚写入热 KV、尚未 Flush 成段的最新边，内存中同步维护无锁 **`L0 Delta Adjacency Overlay`**，按精确逻辑边标识与不可变段 CSR 透明合并，保障亚秒级写后即读一致性；
- **跨模态原子 MVCC 隔离**：每个快照纪元维护极轻量的段级节点存活位图 `SegmentAliveBitmap(Epoch): RoaringBitmap`（单边撤回通过精确边标识抑制，绝不误伤端点节点位图），删除实体零图重排、零倒排重写，彻底根除跨模态幽灵节点；
- **零重建迁移与分支**：由于 `LocalOrdinal` 仅绑定到不可变内容寻址 Segment，段合并、迁移或快照分支仅需更新 Manifest 清单引用，无需重建任何向量图或 CSR 数组。

### 3.2 格式二：`Vortex` 温列存与 `Apache Iceberg v3 Variant` 开放表格式

1. **动态本体对象自适应列裂变（Auto-Shredding + Characteristic Set Clustering）**：
   - 借鉴 **Apache Iceberg v3 `Variant` 规范**：归档器先按实体属性签名（`Characteristic Set Hash`）聚簇排序最小化空值率；
   - 块内出现率 $\ge 5\%$ 或 `TBox` 核心属性自动裂变为原生强类型列（支持 SIMD 与 Min/Max 裁剪）；长尾稀疏或运行期突发属性收入共享 `_variant_overflow` 二进制列 + 字段 Bloom Filter，实现 **Zero-DDL 无锁动态晋升**。
2. **Rust 原生 `Vortex` 内部温列存**：
   - 温层列块（宽属性对象缓存、轻度时序指标块）采用 Rust 原生列存格式 **Vortex**（内置级联 ALP 浮点压缩、FSST 字符串压缩与 FastLanes SIMD 编码，随机点访问较 Parquet 提速 $100\times$ 且与 Apache Arrow 零拷贝互通）。
3. **语义快照清单与开放表协同**：
   - 控制面维护原子的 **Semantic Snapshot Manifest**，将 `(SchemaEpoch, objects_shredded_snap, facts_stated_snap, facts_inferred_snap)` 强绑定，并在导出 Iceberg 时提供对齐物化闭包的视图定义，确保外部 `Trino / Spark / DuckDB` 零插件直读即可获得带推理闭包的完整语义结果；
   - 段级 `RoaringBitmap`、字段 Bloom Filter 与冷向量量化索引封装至 Iceberg 标准 `Puffin` 侧车文件。
