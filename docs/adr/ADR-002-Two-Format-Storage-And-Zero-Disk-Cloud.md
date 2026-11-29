# ADR-002：两套物理格式收束、双时态主键规范与 Zero-Disk 云原生路线

- **状态**：已采纳（Accepted）
- **决策日期**：2026-11-22
- **关联文档**：[01-Ontology-Metamodel-and-Storage.md](../architecture/01-Ontology-Metamodel-and-Storage.md)、[05-Algorithmic-Optimizations-and-Cluster-Ops.md](../architecture/05-Algorithmic-Optimizations-and-Cluster-Ops.md)

## 背景（Context）
早期方案同时存在 7 套物理格式（Fjall SST、CSR、usearch、Lance、Tantivy、TS-Chunk、Iceberg/Puffin）及本地盘 Shared-Nothing `Multi-Raft + Percolator 2PC`，且在物理编码中存在 4 处隐蔽缺陷：`PredId` 位宽 4B/8B 不一致、可变本体类混入不可变实体 ID、`i64/f64` 缺保序内联、`ValidStart` 置于 Value 导致历史有效区间被覆盖。

## 决策（Decision）
1. **零矛盾编码契约**：
   - `EntityId`/`ConceptId`/`FactId` = 64-bit Big-Endian，中间 16-bit 仅编码不可变的租户/分片/聚合根路由前缀（严禁编码可变 Class）；
   - `PredId` 全系统统一为 **`32-bit (4B)`**；
   - `i64 / f64 / TimestampNs / Decimal128` 全部定长保序内联；短字符串（`0x20`）统一采用单一 Tag + 7B 右补 `0x00` 固定 8B 编码，严格保持 UTF-8 字典序；
   - `CF_SPO/POS/OSP` 主键强制包含 `~ValidStart(8B)` 且排在 `~CommitEpoch(8B)` 之前，彻底解决同 `(S,P,O)` 多段有效区间互相覆盖问题。
2. **两套物理格式收束**：
   - **格式一**：热写 LSM-KV + 内容寻址 **不可变统一段**（共置 `mmap CSR`、纯 Rust 向量与 `Tantivy`，段级 `LocalOrdinal (u32)` + 内存无锁 `L0 Delta Adjacency Overlay` + Leveled Compaction $K \le 8$）；
   - **格式二**：Rust 原生 **`Vortex`** 温列存（承载轻时序与宽属性）+ **`Apache Iceberg v3 Variant`** 开放冷湖。
3. **商业集群采用 Zero-Disk 对象存储路线**：
   - 放弃在 V1–V2 自研 `Multi-Raft + Percolator 2PC`，商业版采用 **`SlateDB`（S3 原生 LSM）+ 本地 NVMe 缓存 + `OpenRaft` 轻控制面**；
   - 通过 `OpenRaft` Fencing Token + S3 `If-None-Match` 防单写脑裂，**5–20ms 自适应 Group Commit** 摊销百倍 PUT 成本，低延迟 SLA 档可选 S3 Express One Zone / 轻量 NVMe WAL 层。

## 否决的替代方案（Alternatives Rejected）
- **TiKV 式本地 NVMe Multi-Raft + Percolator 2PC**：研发维护占 60% 以上精力，无法带来 AI/本体语义壁垒（移入远期可选规划）。
- **独立自研全功能时序库（`ontobase-ts`）**：赛道过度内卷，改为保留差异化的 `Stream-to-State` 桥接器 + 轻度 `Vortex` / 商业联邦外部 TSDB。

## 影响与约束（Consequences）
- 研发复杂度下降约 70%，天然获得 Serverless 弹性、Scale-to-Zero 与零拷贝类 Git 分支；
- 分片分裂、节点扩缩容零向量/CSR 重建。
