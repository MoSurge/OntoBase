# 远期可选演进清单（Long-Term Optional Roadmap）

本文档记录在 **OntoBase 核心主线** 阶段被刻意搁置、不纳入短期自研范围的技术方向。所有条目均作为架构预留位，**必须满足明确的量化触发阈值并通过新 ADR 评审后**，才允许启动立项研发，严禁提前过度设计拖垮主线交付节奏。

---

## 远期候选清单与量化触发阈值

| # | 候选方向 | 当前核心主线务实方案 | 启动立项的量化触发阈值（需同时满足） | 架构预留扩展点 |
|---|---|---|---|---|
| **1** | **本地 NVMe Shared-Nothing Multi-Raft + Percolator 2PC 存储引擎** | 开源核心内置本地 `Fjall` + 不可变段，通过 `StorageBackend` 开放自定义分布式存储扩展 | ① 出现明确的 **P99 < 2ms 跨分片强一致多写 OLTP** 场景；<br>② 现有后端扩展无法满足 SLA | `ontobase-traits::StorageBackend`（透明替换，不影响编码、段格式与推理引擎） |
| **2** | **独立全功能分布式时序数据库内核（原 `ontobase-ts`）** | 聚焦核心壁垒 **`Stream-to-State` 迟滞桥接器**；轻时序存统一 `Vortex` 列块，海量时序经 `FederationProvider` 扩展对接外部时序源 | 明确需要十万级写入/秒原始遥测明细与复杂本体图处于同一严格 ACID 事务，且外部联邦成为瓶颈 | 基于 `Vortex` 格式扩展独立时序模块，挂载至 `FederationProvider` / `StorageBackend` |
| **3** | **嵌套时间戳流式递归引擎（DBSP Nested Streams / FlowLog 大内存模式）** | 统一采用 **SCC 分层：无环 DBSP + 带环无 Trace FBF** | ① 强带环稠密图面临持续 $>10\text{k edges/s}$ 删改；<br>② FBF 局部反向证伪在实测中出现显著长尾毛刺且运行环境具备充裕内存 | `ontobase-reasoner` SCC 引擎工厂（按非平凡 SCC 规则级配置切换 `FBF` / `NestedStream`） |
| **4** | **`PGM-Index` 分段几何学习型块内索引** | 标准前缀压缩 SST Block 索引（成熟零风险） | 单节点超百亿三元组实测中，SST 块内索引内存占用持续 **$> 15\%$ 总 DRAM** 且成为首要成本瓶颈 | `ontobase-segment` 内部块索引抽象层（零外部 API 变更） |
| **5** | **`BoxEmbedding<D>` 几何超矩形包含嵌入** | 稠密 `Extended RaBitQ` + 多向量 `MUVERA` + 符号 `TBox` 精确推理 | 大规模生产本体（$>10^5$ 概念）验证 `BoxEmbedding` 对缺失公理预测的 ROI 显著优于 LLM + 符号混合方案 | `ontobase-segment` 向量模态枚举扩展 |
| **6** | **原生 `GraphQL` 协议网关** | 聚焦 **SQL:2023 PGQ / ISO GQL + Native MCP**（后续补 `SPARQL 1.2`） | 社区提出强刚需且外部薄代理层（GraphQL-to-PGQ Proxy）无法满足性能要求 | `ontobase-cli-sdk` 协议适配层插件 |

---

## 演进准入评审流程

任何上述候选方向拟从远期清单转入正式排期前，必须完成三步：
1. 提交包含**真实使用场景、现行方案实测瓶颈数据与成本收益测算**的 RFC；
2. 撰写对应的正式 `docs/adr/ADR-xxx.md`，论证其不破坏 `ontobase-traits` / `OntoBaseBuilder` 的清晰边界，且完全通过 `deny.toml` 许可证防火墙；
3. 附带与现行方案对照的 `benches/` 端到端压测证明（必须达到 $\ge 3\times$ 关键指标改善或解除硬性 SLA 阻塞）。
