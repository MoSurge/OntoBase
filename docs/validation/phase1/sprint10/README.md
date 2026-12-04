# Sprint 10 · 第 19–20 周多模态向量核

本次预检的源码是 Sprint 9 审定提交 `f10a574b5f96d4248ca1f55f372038b2c47b3181`。评审决定新段字节和评测口径。Sprint 10 实现以随后合并的 `origin/develop` 为起点；若合并引入并行变更，在该基线上重跑相关预检。[ADR-018 格式提案](../../../adr/ADR-018-Multimodal-MUVERA-and-MRL-Segments.md) · [两周实施计划](../../../roadmap/PHASE1-IMPLEMENTATION-PLAN.md)

| 材料 | 评审者可核对的内容 |
| --- | --- |
| [依赖、MSRV 与冻结段预检](preflight/dependency-and-fixtures.md) | 锁文件和审计策略指纹、Windows x64 MSVC 的严格依赖审计与 Rust 1.90.0 全工作区构建、原始段字节的读取与查询。新读者实现后须对同一组字节重跑。 |
| [数据集、真值和阈值](preflight/benchmark-contract.md) | MUVERA 与 MRL 的数据来源、版本与采样、可见集合、原始向量穷举、重排上限、逐档质量与耗时比较、离线小样本探针及第 20 周 Release 验收。 |

## 从字段写入到获权检索

**写入和恢复。** 旧 `FieldChange::key()` 用布尔值区分正文与稠密向量。`journal::stage_specs` 的旧定义以 `(scope, predicate, model_id)` 为键，压实时按字段键折叠更新。新字段贯穿 WAL、L0、段读者和压实，均需保留 `media_v2::FieldKey` 的模型、模态和 `valid_start` 语义。验收在同一谓词下写两个模型的同一实体，单独替换或撤回其一，然后在重开及压实前后核对两个模型的当前与历史快照。另测同键规格不符、跨租户/分支写入、失败批次无部分发布。[版本化字段契约](../../../../crates/ontobase-traits/src/media/media_v2.rs) · [本地规格注册与重放](../../../../crates/ontobase-storage-local/src/journal.rs)

**授权、过滤与召回。** `SnapshotSearch` 汇集合并后的 L0、段存活和可见字段；`ground_entities` 还要核对推导证据、目录映射的模型、类型与别名路径。每一路先形成对当前请求可见的候选，再精排和参与 RRF。用仅在隐藏字段、已撤回旧版本或过期 Passage 上不同的成对库，对比公开实体、顺序、分数、证据和审批结果。已授权的 `ExternalUntrusted` 证据仍须触发原有审批下限。多模型计分预算涵盖路由、原始向量读取及重排，按槽披露实际工作量。[段与 L0 快照读](../../../../crates/ontobase-segment/src/search.rs) · [获权混合检索与证据绑定](../../../../crates/ontobase-runtime/src/grounding.rs)

**旧版性能对照。** v0.1 已发布四档 1M × 1024d 稠密向量结果、计分比例和实际运行环境，也记录了不同缩比种子未达到 0.98 的情况。第 20 周复跑原用例时保留这些计数定义，另外报告新模态和前缀截断的结果。[v0.1 原始 ANN 数据与种子敏感性](../../sprint8/week16/README.md)

## 第二次评审实测

**量化内核复评的全部盲测门槛通过。** 两套 MUVERA 语料五档召回均达到 0.95。合成库在 5% / 25% 的 P95 加速为 3.277× / 3.456×。单次正式面板退出 0，16,000 条记录的排序与工作量逐条匹配上一轮。[内核实测与逐例对拍](nibble/README.md) · [机器判定](nibble/blind/gates.json)

上一轮 `59c75ab` 仅用冻结的 32 个校准查询选型后，两套 MUVERA 语料五档召回均达到 0.95，SQuAD 三档 P95 加速均达到 2×。合成库在 5% / 25% 的 P95 加速为 1.568× / 1.890×，该轮正式面板退出 1。[当轮校准记录](retune/README.md) · [当轮机器判定](retune/blind/gates.json)

以下表格与日志保留首轮 `a5f1b0c` 实测。首轮 MUVERA 五档召回中，SQuAD 的 5%、25%、100% 与合成库的 100% 低于批准值 0.95。两份数据在要求的三档均达到 P95 加速门槛。MRL、兼容性、零幽灵专项和工作区门禁通过。首轮正式评测程序退出 1。[首轮机器判定](release/retrieval/gates.json) · [逐档实测与重跑入口](release/retrieval/README.md)

| 正式盲测 | 0.5% | 1% | 5% | 25% | 100% |
| --- | ---: | ---: | ---: | ---: | ---: |
| SQuAD MUVERA Recall@10 | 1.00000 | 1.00000 | **0.93281** | **0.88125** | **0.81328** |
| 离线合成 MUVERA Recall@10 | 1.00000 | 0.99609 | 1.00000 | 0.99922 | **0.85391** |
| SQuAD MRL 256d → 768d 精排 Recall@10 | 1.00000 | 1.00000 | 1.00000 | 1.00000 | 0.98047 |
| SQuAD MRL 512d → 768d 精排 Recall@10 | 1.00000 | 1.00000 | 1.00000 | 1.00000 | 0.98984 |

每个面板有 128 个盲测查询、五档独立业务掩码、五轮 A/B 计时，五个面板共 16,000 组配对测量。5% / 25% / 100% 的 MUVERA P95 加速，SQuAD 为 3.59× / 14.01× / 40.60×，合成库为 3.39× / 5.91× / 17.42×。MRL 256d、512d 的粗排码及每行辅助字节分别为同布局 768d 的 27.27%、51.52%。[环境](release/retrieval/environment.json) · [分项数据与各面板逐查询文件摘要](release/retrieval/summary.json)

实现基线为合入 Sprint 9 的 `b4d1f4d`。下表保留不同性质的分母，离线 MaxSim 的校准样本与正式盲测样本单独统计。复跑的数据准备、独立真值与原生测量入口见[基准脚本说明](../../../../benches/sprint10/README.md)。

| 项目 | Windows x64 MSVC 实测 |
| --- | --- |
| 旧段兼容和数值边界 | 固定图段与多字段段直接读取，另测变形目录、位宽 1–9、零范数、Binary 尾位与相消 FDE。[内核与旧夹具](release/slots-and-fixtures.txt) |
| WAL、模型槽与开库 | 3/3 通过。同一旧读者能打开升级前的库，在第一笔新格式提交后拒绝打开。自定义映射经重封、压实与重开保持可读。[存储专项](release/storage-extended.txt) |
| 稠密 ANN 历史对照 | 1M × 1024d，0.5% / 1% / 5% / 25% 四档各 160/160；5% 与 25% 的计分比例分别为 29,983/800,000 和 55,696/4,000,000。[原始输出](release/ann-1m.txt) |
| 跨模态并发 MVCC | 50,000 次插入、50,000 次删除、512,000 次状态核对、0 差异、0 幽灵节点。[原始输出](release/mvcc-100k.txt) |
| MUVERA 粗排诊断 | 固定 32 个合成校准查询，100% 可见时，无量化 FDE 穷举 Top-128 覆盖 282/320；4-bit FDE 穷举覆盖 281/320，导航覆盖 279/320。25% 可见时三者均为 320/320。[逐查询候选对拍](release/calibration/synthetic-candidate-ceilings.tsv) |
| 获权检索与六插件 | 同一请求覆盖 stdio、HTTP、两组插件；另测同一谓词的多向量和二值槽在热层、封段及历史提交的隐藏双库结果，以及污点行动的 guest / 持久写入计数。[Release MCP 用例](release/mcp-and-plugins.txt) |

### 五项门禁

| 命令 | 本机结果 |
| --- | --- |
| `cargo fmt --all -- --check` | [exit 0](gates/fmt-windows.txt) |
| `cargo clippy --workspace --all-targets -- -D warnings` | [exit 0](gates/clippy-windows.txt) |
| `cargo deny check --deny warnings` | advisories、bans、licenses、sources 全通过。[日志](gates/deny-windows.txt) |
| `cargo test --workspace` | 54 份测试汇总共 248 passed，0 failed，14 ignored。带模型编码并行的首轮中，旧 KBox 用例的取消与 300 ms 超时发生竞争。保留原时限，按 `RUST_TEST_THREADS=1` 复跑整套通过。[日志](gates/test-windows.txt) |
| `cargo +1.90.0 build --workspace` | Windows x64 MSVC 编译成功。[日志](gates/msrv-windows.txt) |

### 校准集与盲测集

MUVERA 在原始 token 上用相同的定向 MaxSim 精排。对冻结的 32 个校准查询，SQuAD 全库 FDE 穷举前 128 名覆盖 265/320，合成库为 282/320。导航、4-bit 穷举与未量化穷举的逐查询差异可定位候选丢失的阶段。正交投影与取消桶内降维的诊断单列；正式测量沿用原投影。[双数据集校准对拍](release/calibration/README.md) · [诊断配置与逐项计数](release/muvera-projection-calibration.txt)

独立 Rust/std 参考核按坐标升序用 f64 累加。在 640 万个原始查询／文档分数中，合成 MaxSim、SQuAD MaxSim、SQuAD 768d cosine 与矩阵穷举的最大绝对误差分别为 5.33e-15、1.07e-14、3.44e-15。两种独立算法在 2,400 组查询／掩码的 Top-10 身份与顺序上逐项一致。[输入和逐组记录的 SHA-256](release/ordered-oracle-sha256.json) · [原序核重跑入口](../../../../benches/sprint10/check_ordered.py)
