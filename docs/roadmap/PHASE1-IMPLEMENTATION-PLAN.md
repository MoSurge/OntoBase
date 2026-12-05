# Phase 1 · v0.2.0 实施计划

Sprint 9 从 `origin/develop` 的 `fc7bedd` 启动。该基线含 v0.1 引擎、双语首页及 `pin-project-lite 0.2.19`。Cargo 工作区有 11 个成员，采用 Edition 2024、resolver 3、MSRV 1.90.0。Python 维持 Windows x64 与 Linux x86_64 glibc 2.28 的 `cp310-abi3` wheel，支持常规 CPython 3.11–3.15。

| Sprint | 本地评审交付 | 判定依据 |
| --- | --- | --- |
| 9 · 第 17–18 周 | 六插件兼容扩展、LLGuidance 导出、带源证据的实体消歧与写入门禁。提案见 [ADR-017](../adr/ADR-017-Plugin-Evolution-and-Extraction-Gate.md)。 | 老插件编译/行为与 v0.1 字节夹具通过。1,000 条违规候选的非法概念或脏类型入库率为 0%，合法对照可写，待审记录不产生生效等价边。 |
| 10 · 第 19–20 周 | ADR-018 冻结新 OSEG 向量修订。纯 Rust RaBitQ 1–9 bit、SquaredL2 / Cosine / InnerProduct、MUVERA 非对称 FDE 与原 Token/Patch 精确 MaxSim/Chamfer 重排、MRL 前缀粗排与全维精排、Binary Hamming/Tanimoto、多模型槽接入获权混合检索。 | 旧图段及多字段夹具可读。复跑 1M × 1024d 固定基准，在 1%、5%、25% 档 Recall@10 各 ≥0.98，维持既有工作量门槛与并发零幽灵。以原始集合穷举为 MUVERA 真值，以完整维度为 MRL 对照，记录召回、P95、内存及原始预算。多向量数据集、过滤率和阈值在该 Sprint 首审预先确定。Binary 对拍包含空交/空并。 |
| 11 · 第 21–22 周 | ADR-019 和新工作区成员 `ontobase-memory`。分离会话情景、定时态语义和程序/技能元数据。巩固保留源 FactId，按访问时间衰减的排名支持 `@immortal`。在原子事务中处理功能属性旧区间闭合、新区间开启与 L2 差分。Stream-to-State 按双阈值和持续窗口发布状态，原始采样走旁路。 | 同一事实连续 50 次失效/再生效，对每个历史边界重算且 L2 零残留。100 Hz 输入以已知进入/恢复时刻为真值，ABox 写入削减 >99.9%，额外翻转为 0。验证重启、源撤回和旁路失败语义。 |
| 12 · 第 23–24 周 | ADR-020 与 Vortex、Iceberg v3 Variant、Parquet 的独立双平台探针。获批后实现 Vortex 温列块、出现率 ≥5% 或核心属性的强类型列、长尾 Variant、Puffin 侧车及 `SemanticSnapshot.lake` 原子引用。实现段包、CLI/MCP/Python 端到端接口，在 ADR 中界定 PGQ/GQL 扩展。 | 先验证 MSVC 与 glibc 2.28、Rust 1.90.0 和严格依赖审计。遇阻提交替代方案报审。用独立标准读者核对导出，用全新实例无损导入段包并对拍查询和推理。扩充统一基准、Quickstart、文档、双平台 wheel、变更记录与 RC 清单。 |

## Sprint 9 第一次评审

在未改产品依赖的隔离副本记录 `cargo deny check --deny warnings`、Rust 1.90.0 编译与无 Python 的默认工作区测试。另在独立 Python 环境验证官方 LLGuidance 消费方。新增产品包、锁文件变更和新增依赖例外均为零。[复跑说明与原始日志](../validation/phase1/sprint9/preflight/README.md)

**首审已确认三项选择。** 穷尽匹配的 v0.1 媒体与语法类型采用版本化扩展，旧入口继续可用。LLGuidance 使用原生 Lark，写入宿主承担集合唯一性、身份、图约束及最终 SHACL。自动归并要求唯一规范身份键与获权类型证据同时成立。缺少可核实身份时，相似度只用于召回与送审。候选冲突和待审同一性在复核前保持独立，防止误合后污染推理。

## Sprint 9 第二次评审

第 17–18 周的准入、来源溯源、受信审批恢复和插件兼容实现已提交本地评审。可从专项索引复跑官方语法消费、1,000 条违规候选双入口审计、独立合法对照及六插件协议验收。[评审记录与原始输出](../validation/phase1/sprint9/README.md) · [ADR-017](../adr/ADR-017-Plugin-Evolution-and-Extraction-Gate.md)

## Sprint 9 实施顺序

| 阶段 | 实现位置 | 硬性验证 |
| --- | --- | --- |
| 第 17 周 · 固定插件与字节契约 | `ontobase-traits` 增加可选目录、条件写、段包、审批恢复和版本化媒体请求。`ontobase-runtime` 通过 Builder 注入使用，`ontobase-storage-local` 实现分支生命周期、schema 原子发布与 fencing。 | 用冻结的 v0.1 下游用法编译旧六插件，覆盖旧枚举 match/结构体字面值/审批单元变体。测试跨租户列举、删除后重启、分支头未变但租约到期、并发换主、过期写零发布、旧 schema 快照、预热零写。对段包在内存后端验证缺失引用、校验失败、CAS 和重试。 |
| 第 17 周 · 固定语法与审批边界 | `ontobase-metamodel` 扩展对象局部投影与精确标量解码。`ontobase-runtime`/`ontobase-kbox` 实现宿主审批上下文与受信恢复入口。 | 同模型现有 XGrammar/JSON Schema 夹具不变。实际导出交给官方 LLGuidance 严格编译及验证 token/EOS。覆盖 `i64::MIN/MAX`、Decimal 定尺度、未知/重复字段、重复数组和无法表达的投影。污点下限与旧插件回退均需测试，对外部影响的未批动作断言 guest=0、业务库写=0。 |
| 第 18 周 · 打通写入路径 | 由 `ontobase-query` 和 runtime 共用获权检索，连接 metamodel 校验、来源溯源、条件写和推理调度。CLI 和 Python 暴露宿主门禁；MCP 提供获权 grammar 读取，抽取写入须受绑定宿主决策和写权限管控。 | 两套六插件分别运行同一契约。覆盖高/中/无匹配、消歧同分、与业务语义矛盾、冲突解除、撤回与分支重启，核对当前与旧 E。正文撤权或过期后按调用者过滤，隐藏诱饵双库的公开输出一致。验证同键重试、Python 同步释放 GIL/异步取消和 MCP 双传输；查验来源 FactId 与污点。 |
| 第 18 周 · 本地停审 | 运行下列工作区门禁和 Release 专项，归档 `docs/validation/phase1/sprint9/`，以 Conventional Commit 和 DCO 在当前特性分支提交。 | 提供基线、命令、种子、逐例分类、分子/分母、正对照、重开后的持久结果及六插件和安全回归的原始日志，待本地审查。 |

### CHK-08 的 1,000 条如何计数

固定种子，十组各 100 条，保留每例独立 ID 及预期裁决。覆盖未知类、越界谓词/域、错误标量类型、整数/小数精度或溢出、枚举或模式违例、重复键/值与基数、跨节点类型或路径违例、来源版本缺失或过期、跨租户或无权证据、伪造污点与夹带非法项的混合批。模型标签或 Passage 中的自然语言不具有宿主权限。在两种入口复用同一组 ID，一路经过外部受限语法，另一路将候选直接交给写入门禁。按唯一 ID 汇总，双入口不扩大分母。

通过条件为重开实例后 **1,000 条中可见或持久化的非法业务事实数为 0，受污染的批次提交数为 0**。逐例另外记录解码拒绝、宿主拒绝和合法诊断处置；用有权限的测试审计者检查原始 Stated、Inferred、索引与溯源，不以低权调用者的空查询冒充零入库。独立合法对照必须确实完成新建、高确信归并、待审无损拆分、冲突诊断和同键重放。单独统计 `ExternalUntrusted` 覆盖率、来源边完整率及重开后的事务纪元。

### 五项本机门禁

```shell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo deny check --deny warnings
cargo test --workspace
cargo +1.90.0 build --workspace
```

各 Sprint 从当时已合并的 `origin/develop` 创建独立特性分支。新增产品依赖先隔离探测、报审再锁定，执行期保留既有测试与对应的 Release 专项。每个 Sprint 的第二评审点为本地签署提交。v0.2.0 RC 的最终评审与签发分别进行。[工程规约](../../AGENTS.md) · [远期选项的准入约束](LONG-TERM-OPTIONAL-ROADMAP.md)

## Sprint 10 第 19–20 周

第 19 周先验证字节格式、度量与槽身份，第 20 周再连通检索、重排及受权读视图。格式表和基准口径在首次评审确定，实施期按已固定的数据、过滤集合和候选预算报出实测结果。[ADR-018](../adr/ADR-018-Multimodal-MUVERA-and-MRL-Segments.md) · [首审材料与预检](../validation/phase1/sprint10/README.md)

| 周次 | 实现与验收顺序 |
| --- | --- |
| 19 | 新读者读取两份冻结段，旧写入按原修订编码。先验收新修订的目录、显式标签、64B 对齐、原始数据寻址和损坏拒绝，再验证各位宽标量与 SIMD、二值空并与尾位、不同度量及 MRL 前缀分数。使用同谓词两个模型、精确槽撤回、重开与压实验证 L0 和不可变段的优先级。 |
| 20 | 接入 MUVERA 查询与文档两种 FDE、可见候选的原 Token/Patch 精排、MRL 全维精排和授权 RRF。对同一查询的同一可见集合独立穷举；逐档发布召回、候选覆盖、延迟、工作量与内存。复跑 v0.1 百万稠密 ANN、跨模态并发、授权和六插件回归。 |

第二次评审以合并 Sprint 9 的 `b4d1f4d` 为基线，按首审冻结的 SQuAD、离线语料、MaxSim 真值和 128 候选上限验收。历史字节夹具、旧读者开库门禁、1M 稠密 ANN 和 10 万次并发均有独立日志。正式读数与逐档达标情况见[第二次评审实测](../validation/phase1/sprint10/README.md#第二次评审实测)。

首轮 `a5f1b0c` 有四档 MUVERA 召回低于 0.95。`59c75ab` 补齐召回，合成库 5% / 25% 的 P95 加速为 1.568× / 1.890×。随后仅优化量化点积内核，在同一口径的单次盲测中把这两档提升至 3.277× / 3.456×，全部门槛通过。Sprint 10 进入本地提交报审。[首轮判定](../validation/phase1/sprint10/release/retrieval/gates.json) · [第二轮实测](../validation/phase1/sprint10/retune/README.md) · [内核与最终盲测](../validation/phase1/sprint10/nibble/README.md)

## Sprint 11 第一次评审

Sprint 10 的四笔提交已获终审批准。第 21 周拟由 runtime 装配 `ontobase-memory`，先完成三层记忆、巩固支撑及时间功能属性的原子区间替换。第 22 周接入事件时间迟滞桥、可重放明细旁路和故障恢复。等 Sprint 10 合入后，从最新 `origin/develop` 建正式分支并核对基线差异。本轮仅提交设计、依赖探针和独立验收真值。[ADR-019 提案](../adr/ADR-019-Bitemporal-Agent-Memory-and-Stream-Bridge.md) · [首审实测索引](../validation/phase1/sprint11/README.md)

## Sprint 11 第二次评审

实施基线为 Sprint 10 合并提交 `e03d278`。受管槽、三层记忆、来源与授权域隔离、迟滞桥已接入六插件运行时。CHK-03 在本地和独立内存栈各核对 30,906 个点查与递归证明；100 Hz 遥测在四组回放中均以 4 行 ABox 变更发布 120,000 个样本对应的两段状态。第二次评审已通过，分支已推送至 `fe1e0f4`。[ADR-019](../adr/ADR-019-Bitemporal-Agent-Memory-and-Stream-Bridge.md) · [验收及门禁索引](../validation/phase1/sprint11/README.md) · [Push CI](https://github.com/MoSurge/OntoBase/actions/runs/47451387580)

## Sprint 12 第一次评审

Sprint 11 第二次评审已通过，首审隔离基线为 `fe1e0f4`。第 23 周拟做温列块、三表快照与独立标准读者，第 24 周拟做可恢复段包、协议与 wheel 对拍。拟议的 Vortex/Iceberg/Parquet 集成组合未通过原工作区严格审计，已提交替代路线供首审。第二次评审和 v0.2.0 RC 最终签发分别验收。[ADR-020](../adr/ADR-020-Vortex-Iceberg-Lake-and-Bundle-Export.md) · [依赖实测与阻断](../validation/phase1/sprint12/README.md) · [专项验收契约](../validation/phase1/sprint12/acceptance-contract.md)

## Sprint 12 分项夹具复审

PR #26 合入 `abd3da2` 后，按批准的范围分别复验冷湖与温层。独立 Iceberg 表读者按两个显式快照重读两份原生产物，独立 Vortex 读者验证最小无压缩子集。温层原策略双平台通过；冷湖有一项精确重复版本候选待裁决。产品依赖放行后按温冷归档、段包恢复、公开接口及有界路径、统一基准的顺序实施。[分项复审证据与待裁决条目](../validation/phase1/sprint12/fixture-review/README.md)
