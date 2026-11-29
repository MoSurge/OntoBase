# ADR-002：两套物理格式收束与双时态主键规范

- **状态**：已采纳（Accepted）
- **决策日期**：2026-11-22
- **关联文档**：[01-Ontology-Metamodel-and-Storage.md](../architecture/01-Ontology-Metamodel-and-Storage.md)、[05-Algorithmic-Optimizations-and-Cluster-Ops.md](../architecture/05-Algorithmic-Optimizations-and-Cluster-Ops.md)

## 背景（Context）
传统多模数据库往往为每种模态引入独立存储格式（导致 MVCC、GC、备份与崩溃恢复重复实现多遍），且在物理编码中常见 4 类隐蔽缺陷：`PredId` 位宽不一致、可变本体类混入不可变实体 ID、`i64/f64` 缺保序内联、`ValidStart` 置于 Value 导致历史有效区间被覆盖。

## 决策（Decision）
1. **零矛盾编码契约**：
   - `EntityId`/`ConceptId`/`FactId` = 64-bit Big-Endian，中间 16-bit 仅编码不可变的租户/分区/聚合根路由前缀（严禁编码可变 Class）；
   - `PredId` 全系统统一为 **`32-bit (4B)`**；
   - `i64 / f64 / TimestampNs / Decimal128` 全部定长保序内联；短字符串（`0x20`）统一采用单一 Tag + 7B 右补 `0x00` 固定 8B 编码，严格保持 UTF-8 字典序；
   - `CF_SPO/POS/OSP` 主键强制包含 `~ValidStart(8B)` 且排在 `~CommitEpoch(8B)` 之前，彻底解决同 `(S,P,O)` 多段有效区间互相覆盖问题。
2. **两套物理格式收束**：
   - **格式一**：热写 LSM-KV（默认本地实现采用 `Fjall`）+ 内容寻址 **不可变统一段**（共置 `mmap CSR`、纯 Rust 向量与 `Tantivy`，段级 `LocalOrdinal (u32)` + 内存无锁 `L0 Delta Adjacency Overlay` + Leveled Compaction $K \le 8$）；
   - **格式二**：Rust 原生 **`Vortex`** 温列存（承载轻时序与宽属性）+ **`Apache Iceberg v3 Variant`** 开放冷湖导出。
3. **存储后端解耦**：
   - 核心引擎不绑定本地盘或特定分布式存储协议，所有读写经由 `StorageBackend` 与 `CatalogControlPlane` Trait 抽象；
   - 独立全功能时序库引擎与重型本地多副本分布式事务层均不纳入核心主线（见远期评估清单）。

## 影响与约束（Consequences）
- 全系统仅维护两套核心物理格式，MVCC、崩溃恢复与跨模态一致性大幅简化；
- `LocalOrdinal` 绑定到不可变段而非可变分片，段合并、迁移与分支快照均无需重建向量图或 CSR。
