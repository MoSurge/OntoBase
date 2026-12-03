# Sprint 10 · 第 19–20 周第一次评审

本次预检的源码是 Sprint 9 审定提交 `f10a574b5f96d4248ca1f55f372038b2c47b3181`。评审决定新段字节和评测口径。Sprint 10 实现以随后合并的 `origin/develop` 为起点；若合并引入并行变更，在该基线上重跑相关预检。[ADR-018 格式提案](../../../adr/ADR-018-Multimodal-MUVERA-and-MRL-Segments.md) · [两周实施计划](../../../roadmap/PHASE1-IMPLEMENTATION-PLAN.md)

| 材料 | 评审者可核对的内容 |
| --- | --- |
| [依赖、MSRV 与冻结段预检](preflight/dependency-and-fixtures.md) | 锁文件和审计策略指纹、Windows x64 MSVC 的严格依赖审计与 Rust 1.90.0 全工作区构建、原始段字节的读取与查询。新读者实现后须对同一组字节重跑。 |
| [数据集、真值和阈值](preflight/benchmark-contract.md) | MUVERA 与 MRL 的数据来源、版本与采样、可见集合、原始向量穷举、重排上限、逐档质量与耗时比较、离线小样本探针及第 20 周 Release 验收。 |

## 从字段写入到获权检索

**写入和恢复。** 旧 `FieldChange::key()` 用布尔值区分正文与稠密向量。`journal::stage_specs` 的旧定义以 `(scope, predicate, model_id)` 为键，压实时按字段键折叠更新。新字段贯穿 WAL、L0、段读者和压实，均需保留 `media_v2::FieldKey` 的模型、模态和 `valid_start` 语义。验收在同一谓词下写两个模型的同一实体，单独替换或撤回其一，然后在重开及压实前后核对两个模型的当前与历史快照。另测同键规格不符、跨租户/分支写入、失败批次无部分发布。[版本化字段契约](../../../../crates/ontobase-traits/src/media/media_v2.rs) · [本地规格注册与重放](../../../../crates/ontobase-storage-local/src/journal.rs)

**授权、过滤与召回。** `SnapshotSearch` 汇集合并后的 L0、段存活和可见字段；`ground_entities` 还要核对推导证据、目录映射的模型、类型与别名路径。每一路先形成对当前请求可见的候选，再精排和参与 RRF。用仅在隐藏字段、已撤回旧版本或过期 Passage 上不同的成对库，对比公开实体、顺序、分数、证据和审批结果。已授权的 `ExternalUntrusted` 证据仍须触发原有审批下限。多模型计分预算涵盖路由、原始向量读取及重排，按槽披露实际工作量。[段与 L0 快照读](../../../../crates/ontobase-segment/src/search.rs) · [获权混合检索与证据绑定](../../../../crates/ontobase-runtime/src/grounding.rs)

**旧版性能对照。** v0.1 已发布四档 1M × 1024d 稠密向量结果、计分比例和实际运行环境，也记录了不同缩比种子未达到 0.98 的情况。第 20 周复跑原用例时保留这些计数定义，另外报告新模态和前缀截断的结果。[v0.1 原始 ANN 数据与种子敏感性](../../sprint8/week16/README.md)
