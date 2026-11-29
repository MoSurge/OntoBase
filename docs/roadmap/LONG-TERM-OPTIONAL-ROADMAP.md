# 远期可选自研规划（Long-Term Optional Roadmap）

本文档记录在 **OntoBase v3.0（Phase 0–2）** 阶段被**刻意搁置、不投入重资产自研**的技术方向。所有条目均作为架构预留位，**必须满足明确的量化触发阈值并通过新 ADR 评审后**，才允许启动立项研发，严禁提前过度设计拖垮主线交付节奏。

---

## 远期自研候选清单与量化触发阈值

| # | 候选模块 | v3.0 当前务实替代方案 | 启动自研的量化触发阈值（需同时满足） | 架构预留扩展点 |
|---|---|---|---|---|
| **1** | **本地 NVMe Shared-Nothing Multi-Raft + Percolator 2PC 存储引擎** | 商业版采用 **Zero-Disk `SlateDB` on S3 + NVMe 缓存 + Group Commit / S3 Express WAL** | ① 出现规模化付费客户要求 **P99 < 2ms 跨分片强一致多写 OLTP**；<br>② 实测 S3 Express One Zone + 轻量 NVMe WAL 仍无法满足其 SLA | `ontobase-traits::StorageBackend`（完全透明替换，不影响上层编码、段格式与推理引擎） |
| **2** | **独立全功能分布式时序数据库内核（原 `ontobase-ts`）** | 聚焦核心壁垒 **`Stream-to-State` 迟滞桥接器**；轻时序存统一 `Vortex` 列块，海量时序联邦下推 ClickHouse / GreptimeDB | ① 大量付费客户明确要求**十万级写入/秒原始遥测明细与复杂本体图处于同一分布式 ACID 事务**；<br>② 外部 TSDB 联邦网络/一致性开销成为确认瓶颈 | 基于 `Vortex` 格式扩展独立时序分片，挂载至 `FederationProvider` / `StorageBackend` |
| **3** | **嵌套时间戳流式递归引擎（DBSP Nested Streams / FlowLog 大内存模式）** | 商业版与开源版统一采用 **SCC 分层：无环 DBSP + 带环无 Trace FBF** | ① 出现超大内存商业集群客户，其**强带环稠密图面临持续 >10k edges/s 删改**；<br>② FBF 局部反向证伪在实测中出现显著长尾延迟毛刺且客户愿承担 $5\times \sim 10\times$ 内存成本 | `ontobase-reasoner` SCC 引擎工厂（按非平凡 SCC 规则级配置切换 `FBF` / `NestedStream`） |
| **4** | **`PGM-Index` 分段几何学习型块内索引** | 标准前缀压缩 SST Block 索引（成熟零风险） | 单节点超百亿三元组实测中，SST 块内索引内存占用持续 **$> 15\%$ 总 DRAM** 且成为首要成本瓶颈 | `ontobase-segment` 内部块索引抽象层（零外部 API 变更） |
| **5** | **`BoxEmbedding<D>` 几何超矩形包含嵌入** | 稠密 `Extended RaBitQ` + 多向量 `MUVERA` + 符号 `TBox` 精确推理 | 学术界与工业界在大规模生产本体（$>10^5$ 概念）上验证 `BoxEmbedding` 对缺失公理预测的 ROI 显著优于 LLM + 符号混合方案 | `ontobase-segment` 向量模态枚举扩展 |
| **6** | **原生 `GraphQL` 协议网关** | 聚焦 **SQL:2023 PGQ / ISO GQL + Native MCP**（Phase 2 补 `SPARQL 1.2`） | 社区/企业客户提出强刚需且薄代理层（External GraphQL-to-PGQ Proxy）无法满足性能要求 | `ontobase-cli-sdk` 协议适配层插件 |

---

## 演进准入评审流程

任何上述候选方向拟从“远期备注”转入正式排期前，必须完成三步：
1. 提交包含**真实客户场景、现行方案实测瓶颈数据与成本收益测算**的 RFC；
2. 撰写对应的正式 `docs/adr/ADR-xxx.md`，论证其不破坏公开主仓（`ontobase`）与下游商业私有仓（`ontobase-enterprise`）之间的单向 `ontobase-traits` / `OntoBaseBuilder` 边界，且完全通过 `deny.toml` 许可证防火墙；
3. 附带与现行方案对照的 `benches/` 端到端压测证明（必须达到 $\ge 3\times$ 关键指标改善或解除硬性 SLA 阻塞）。
