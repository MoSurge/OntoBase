# Sprint 15 第一次评审 · 合并基线预检

基线为 `eca77b31858b80e72f190968f5de510be74b5d76`（PR #32），分支为 `feat/sprint15-traits-freeze-qa-v030`。此处记录当前 0.2.0 版本工作树的预检结果；候选版版本升级、全规模三路生成、双平台 Release 制品和托管演练另在后续评审记录。[ADR-023 提案](../../../../adr/ADR-023-Trait-Stability-and-v030-Release.md) · [Phase 2 路线图](../../../../roadmap/PHASE2-IMPLEMENTATION-PLAN.md)

## 清理与保留资产

已核验 `611cf4a` 属于 `origin/develop`，而 `209dc07` 属于 `origin/main`。清理的本地分支是 `feat/sprint14-rdf-sparql-compat` 和 `chore/register-release-dispatch`。后者的 `s13-dispatch/OntoBase` 工作树移除前为干净状态；当前仅保留主检出。对 `target` 下 12 个直接子目录先核验绝对路径、名称及零 Git 跟踪文件，再删除。最后一个目录删除时 D: 可用 **151,005,155,328 B（140.63 GiB）**。资产复查结束时可用 150,833,430,528 B，较清理前净增约 110.67 GiB；测量期间评测缓存亦在写入。[清理逐项目录](cleanup.txt)

清理前后比较相对路径、文件类型、长度和修改时间的 SHA-256。五门禁、GGUF 安装及检索器冷编译完成后，又逐目录比对了一次，八个目录在三次核验中的记录完全一致。第三次采集时 D: 可用 129.36 GiB。此项是文件系统元数据核验，制品和模型的内容散列采用各自专项的记录。[清理前](assets-before.json) · [清理后](assets-after.json) · [门禁及冷编译后](assets-at-review.json) · [只读采集脚本](asset_inventory.py)

| 保留位置 | 复核文件数 |
| --- | ---: |
| `target/release/` | 11,660 |
| `target/phase1/sprint10/{real,synthetic,synthetic-ci,corpus}` | 20、9、7、2 |
| `target/s12-fixtures/table-reader/` | 500 |
| `dist/v0.2/` | 9 |
| 仓库外 `OntoBase-paper-assets/sprint10` 冷备 | 7,345 |

## 首审原始证据

| 核对项 | 证据和复跑入口 |
| --- | --- |
| 基线门禁 | [fmt](gates/fmt.log) · [Clippy 全目标](gates/clippy.log) · [严格 cargo-deny](gates/deny.log) · [Rust 1.90.0 构建](gates/msrv.log) · [无 Python 默认工作区测试](gates/test.log)。运行 `python docs/validation/phase2/sprint15/preflight/gates.py GATE`，其中 GATE 为 `fmt`、`clippy`、`deny`、`msrv` 或 `test`。 |
| 插件 API 清点 | [公开类型逐项表](traits/items.md) · [方法、缺省错误与委托](traits/methods.md) · [两个已发布版本与基线的比较](traits/summary.json) |
| 独立外部消费者 | [当前 Rust 消费者、Serde 编译负例、历史字节向量、冻结 v0.2 U7](contracts/README.md) |
| 等 Token QA | [模型来源、后端与校验和](qa/model.json) · [CPU 和内存](environment.json) · [探针驱动](qa/run_probe.py) |
| 发布供应链 | [SBOM 核查](sbom-baseline.json) · [发布工作流锚点与合并基线的逐包比较](sbom-anchors.json)。在隔离目录复制已签发的两份 v0.2 许可证声明，指定 `--reviewed-revision eca77b31858b80e72f190968f5de510be74b5d76` 运行 `release/sbom.py`。实际核对 421 份注册表归档散列、12 个内部成员与 209 个不同声明文本，策略文件 LF 规范 SHA-256 为 `772f4ebfc99292f918402dbf3998e02b961dab712ca26faa2a581fddda74fb94`。 |

本轮运行环境为 Windows x64 MSVC、i5-13500H（12 核 16 线程）、约 31.73 GiB 物理内存。Rust stable 为 1.100.1，MSRV 为 1.90.0，cargo-deny 为 0.22.2。Rust 构建、QA 检索器、GGUF、Python venv 和外部消费者使用各自的临时目录。[工具链与硬件](environment.json)

| 基线门禁 | 退出码 | 墙钟秒数 |
| --- | ---: | ---: |
| fmt | 0 | 12.277 |
| Clippy 全工作区、全目标、警告视为错误 | 0 | 372.213 |
| cargo-deny，公告、禁用包、许可证、来源 | 0 | 7.036 |
| Rust 1.90.0 工作区构建 | 0 | 858.846 |
| 无 Python 默认工作区测试 | 0 | 1,182.767 |

测试日志报告 **356 通过、0 失败、17 项原标记忽略**。测试子进程的 PATH 无 Python，设置了 `PYO3_NO_PYTHON=1`。以上墙钟包含并行执行中的编译器及构建目录锁等待，供复核运行成本。

## 六题 GGUF 实测

| 方法 | 证据精确率 | 证据召回 | 可支持覆盖 | 生成 EM / F1 | 弃答 | 格式无效 | 缺证据或答案不符的代理指标 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| vector | 7/18 | 7/8 | 4/5 | 1/6 · 1/6 | 0/6 | 4/6 | 2/2 |
| k_hop | 7/12 | 7/8 | 4/5 | 2/6 · 2/6 | 0/6 | 2/6 | 3/4 |
| ppr_pcst | 7/12 | 7/8 | 4/5 | 2/6 · 2/6 | 0/6 | 3/6 | 2/3 |

模型每次只看到该路获权提示。原脚本保留 6 个问题作为每路生成指标的分母，合法非空作答为代理指标分母。模型 tokenizer 的上下文为 290–329 token、完整提示为 357–402 token。原脚本和观察器均退出 0，18 次生成共 178.087 秒，基准用时 193.624 秒。检索、完整提示及原始生成中的隐藏或过期诱饵均为 0/18，格式无效子集为 0/9，正控 32/32。[原始提示与答案](qa/ci/qa/cases.jsonl) · [每次计时及停止原因](qa/ci/timings.jsonl) · [按题合计](qa/ci/probe.json) · [原始指标](qa/ci/qa/summary.json) · [运行日志](qa/ci/run.log)
