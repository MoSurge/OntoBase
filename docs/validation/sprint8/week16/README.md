# OntoBase v0.1 公开评测报告

本报告随本地 Release Candidate 提交终审。基准与四份原生候选制品使用提交 `001578a`。基准使用种子 `42`，在 Windows x64 的 Intel Core i5-13500H（16 个逻辑处理器，31.7 GiB 内存）上以 Rust 1.90.0 Release 构建运行。仓库包含全部评测输入、逐例结果及硬件与工具链记录。语料、过滤分布、查询数和计时边界均列在对应指标旁，便于与自己的负载比较。

从仓库根目录复跑，需 Python 3.11+、Rust 工具链和构建依赖。首次 Cargo 构建需要访问 crate 源或预填充的 Cargo 缓存。

```shell
python benches/run.py --suite all --profile release --seed 42 --output results/v0.1
python benches/run.py --suite all --profile ci --seed 42 --output results/ci
```

[运行器说明](../../../../benches/README.md) · [Release 环境](benchmarks/release/environment.json) · [Release 全量结果](benchmarks/release/summary.json) · [CI 环境](benchmarks/ci/environment.json) · [CI 缩比结果](benchmarks/ci/summary.json)

两个档位均在已提交源码上完成，状态为 `passed`。Release 包含 10 万步逐步推理对拍、百万行过滤检索、24 道 QA 和 10 万次跨模态变更。CI 包含 256 步推理、10,000 × 128 维向量、6 道 QA 和 10,000 次跨模态变更。两档均执行两个真实 WAL 故障切点。

## 带环删改与授权证明

100 条独立轨迹各执行 1,000 次修改，分别覆盖稠密递归图与交叉持股环。每条轨迹从 4 个顶点、12 条有向边的完全图开始，19 个物理证据槽允许独立支撑。每一步都从当前显式事实重新枚举简单证明路径，在 4 个结论、2 个有效时刻、3 种角色上核对可见证明、权限、计数和精确分值。负载含强根降分与撤回、权限变更、有效区间缩短与恢复。延迟只计增量更新，进程耗时还包括独立重算和核对。峰值 RSS 取测试进程的 Windows 工作集峰值。[逐步结果（gzip CSV）](benchmarks/release/reasoner/edits.csv.gz) · [分类计数与计时](benchmarks/release/reasoner/summary.json)

100,000 次更新合计核对 2,400,000 组结论、时刻与角色，并检查 6,351,904 个授权证明，**差异为 0**。增量更新 P50 / P95 / P99 分别为 **62.6 / 241.6 / 324.5 µs**。含重算的墙钟耗时 18.260 秒，测试进程峰值 RSS 为 **10,039,296 字节（9.57 MiB）**。两种规则分别验证了 50 次强根降分与 50 次强根撤回。[完整测试输出](benchmarks/release/reasoner/test.log)

## 过滤 ANN

在 4 个分片上生成共 100 万条 1024 维向量，包含 64 个主题、每主题 6 维低秩子空间与残差噪声，使用 4-bit Extended RaBitQ。每档过滤条件测试 16 个查询，以原始 f32 向量的穷举 L2 Top-10 为真值。Recall 以每档 160 个真值席位为分母。计分占比取该档总计分数除以总可见数。查询延迟不含建图或生成真值。可重放的逐例输出保留真值和返回的十个序号。[逐查询真值与结果](benchmarks/release/ann/queries.jsonl) · [过滤率汇总](benchmarks/release/ann/summary.json)

| 选择率 | 路由 | 命中 / 真值 | 计分 / 可见行 | 查询均值 / P95（ms） | 相对 SIMD 穷举的平均加速 |
| --- | --- | ---: | ---: | ---: | ---: |
| 0.5% | 直接扫描可见集 | 160/160 | 80,000/80,000（100%） | 8.538 / 11.160 | 0.98× |
| 1% | ACORN-1 | 160/160 | 26,379/160,000（16.487%） | 11.008 / 12.417 | 1.48× |
| 5% | ACORN-1 | 160/160 | 30,027/800,000（3.753%） | 7.848 / 9.895 | 9.25× |
| 25% | ACORN-1 | 160/160 | 56,650/4,000,000（1.416%） | 8.902 / 11.458 | 38.12× |

四档的 Recall@10 均为 **1.000**。计分数含路由原型。延迟按单查询串行合并四个分片，交替测量 ANN 与同一可见集的 AVX2 穷举。含数据生成、建图、真值与测量在内的总耗时为 273.34 秒，进程峰值 RSS 为 3,415,609,344 字节。[完整测试输出](benchmarks/release/ann/test.log)

缩比档另测 50% 的单跳掩码游走。修正前，空间排序的入口集中在同一邻域，第三条查询漏掉全部十个真值，该档合计 30/40。候选版本在已获权的可见行中分层选取补充入口，入口计分占用既有搜索预算。同一查询和同一过滤集合重跑，该档达到 40/40。[修正前逐例记录](diagnostics/ann-seed42-before.log) · [修正后逐例记录](benchmarks/ci/ann/queries.jsonl)

**种子敏感性。** 另测 3 个缩比面板，每档各有 40 个真值席位。种子 1 在 50% 档为 38/40（0.95）。种子 7 在 25% 和 50% 档均为 39/40（0.975）。这两个面板触发了 0.98 断言。种子 1337 各档通过。固定种子验收中的召回率应结合具体过滤集合与样本量解读。[种子 1](diagnostics/ann-seed1.log) · [种子 7](diagnostics/ann-seed7.log) · [种子 1337](diagnostics/ann-seed1337.log)

## 同预算 Grounded QA

从公开的 2WikiMultihopQA 与 LongMemEval 固定版本抽取并整理多跳关系、带日期的事实及其证据标识。样本包含改写的问题和用于测试时间回溯的问题。向量基线使用确定性的 256 维词与相邻词对特征哈希。两个图方法从相同向量排名取种子。三路使用相同的源提交、调用者权限、有效时刻与预算。完整证据序列化上限为 800 个 UTF-8 字节 token，加上问题、时刻及生成指令后，上限为 1,152。边、证明和结构开销计入预算。证据 P/R 按微平均汇总。可支持覆盖率要求找齐该题全部标注证据，分母仅含有有效答案的题。[输入与出处](../../../../benches/qa/samples.json) · [逐题上下文与提示](benchmarks/release/qa/cases.jsonl) · [检索汇总与分母](benchmarks/release/qa/summary.json)

Release 共 24 题，其中 22 题有可见答案，2 题处于事实出现前。CI 从同一语料选 6 题。清除诱饵后的对照库与含诱饵库返回相同的授权排名、证据和解释。提前业务时刻并赋予特权的正对照看到了全部 32 个诱饵。公开查询中隐藏或过期诱饵泄漏数为 **0**。

| 方法 | 证据精确率 | 证据召回率 | 可支持覆盖率 | 实际最大上下文 / 完整提示 token |
| --- | ---: | ---: | ---: | ---: |
| 纯向量 | 26/72（36.11%） | 26/32（81.25%） | 16/22（72.73%） | 699 / 969 |
| 普通二跳 | 25/48（52.08%） | 25/32（78.13%） | 15/22（68.18%） | 655 / 925 |
| PPR + PCST | 24/48（50.00%） | 24/32（75.00%） | 14/22（63.64%） | 616 / 886 |

在这组小样本上，纯向量找齐证据的问题最多，普通二跳的证据精确率最高。两种图方法都为连通边及其证明支付 token 成本。结论限于这组经过整理的问题、给定的嵌入方式和预算。[语料许可与度量定义](../../../../benches/qa/README.md)

本次运行没有配置本地生成权重。配有 GGUF 和 `llama-cpp-python` 的环境可用下列命令测量答案 EM/F1、弃答及缺少证据支持的答案比例。运行器保存模型 SHA-256、后端版本、原始生成与引用，同时用模型自己的 tokenizer 复核输入上限。

```shell
python benches/run.py --suite qa --profile release --seed 42 --output results/v0.1-model --qa-model MODEL.gguf
```

## WAL 恢复与跨模态 MVCC

两次故障均由真实子进程在本地 WAL 边界终止。其一在持久化前退出，其二在持久化后、向调用方应答前退出。父进程重开同一目录，用原幂等键重试，核对回执、可见效果数及提交纪元。跨模态部分使用并发写入与持有快照的读者，逐个对照图、向量与全文可见节点。[崩溃注入原始日志](benchmarks/release/recovery/crash.log) · [逐次快照](benchmarks/release/recovery/snapshots.jsonl) · [恢复与并发汇总](benchmarks/release/recovery/summary.json)

| 物理退出点 | 子进程退出码 | 恢复时的分支头 / 回执数 | 同键重放并再次重启 |
| --- | ---: | ---: | --- |
| WAL 提交前 | 71 | E0 / 0 | E1，恰一条预期效果，回执完全相同 |
| 持久化后、应答前 | 72 | E1 / 1 | E1，恰一条预期效果，回执完全相同 |

两次故障均观察到 **0 部分提交、0 重复效果**。4 个写者和 2 个读者对 256 个逻辑节点执行 50,000 次插入与 50,000 次删除。并发负载耗时 13.263 秒，期间发布 33 次段集。逐一核对 2,000 个写入快照中的 512,000 个节点状态，**0 偏差、0 幽灵节点**。这项试验覆盖进程终止与重启，硬件掉电行为取决于持久化设备。[并发运行原始输出](benchmarks/release/recovery/mvcc.log)

## 安装与 Phase 0 交付核验

Quickstart 从 HTTP 镜像取得并校验本平台的 CLI 和 wheel，完成 Python 建模、SHACL 拒绝、带环授权证明、PGQ/GQL 对拍，随后启动 CLI 的 MCP 服务并调用四个工具，验证检索、沙盘、污点审批与低风险 Wasm 动作。重启后再次检查幂等回执和新旧快照。Windows 每轮使用新的安装和应用缓存。宿主内核与 OS 页缓存可复用。Linux 每轮重新引导到空内存盘。计时包含本机 HTTP 传输，公网下载速度由实际链路决定。[六次安装、计时与原始日志](quickstart/README.md) · [复跑指南](../../../../quickstart/README.md)

| 从获取制品到完成重启核对 | 第一次 | 第二次 | 第三次 |
| --- | ---: | ---: | ---: |
| Windows x64，CPython 3.14.10 | 27.687 秒 | 20.063 秒 | 20.012 秒 |
| Linux x86_64、glibc 2.28，CPython 3.13.18 | 5.934 秒 | 4.870 秒 | 5.286 秒 |

六项本机门禁均以退出码 0 完成。`cargo test --workspace --locked` 为 219 通过、0 失败、10 项按定义忽略。四维运行器单独调用所需的 Release 与 CI 专项。每个测试进程的结果均可在对应目录查看。严格依赖审计的 advisories、bans、licenses、sources 四项均为 `ok`。

| Phase 0 核验项 | 原始证据 |
| --- | --- |
| 格式、所有目标 Clippy、严格依赖审计及工作区测试 | [fmt](fmt.txt) · [Clippy](clippy.txt) · [cargo-deny](deny.txt) · [test](test.txt) |
| Rust 1.90.0 与优化构建 | [MSRV 工作区](msrv-windows.txt) · [Release 工作区](build-release-windows.txt) · [Linux CLI 链接](build-release-linux-cli.txt) |
| 六大插件替换与协议一致性 | [双后端六插件验收](../../sprint7/week14/six-plugins-release.txt) · [双后端 × 双传输 MCP](../week15/mcp-contract-release.txt) |
| Python 和原生产物 | [Windows wheel 构建](build-release-windows-wheel.txt) · [Linux wheel 构建](build-release-linux-wheel.txt) · [第 15 周 CPython 3.11–3.15 双平台矩阵](../week15/README.md) · [四份候选制品与 SHA-256](../../../../release/v0.1/manifest.json) |
| 许可证与再分发 | [项目许可证与第三方声明](../../../../release/README.md) · [wheel 内嵌通知与 RECORD 校验](wheel-notices.txt) |

[v0.1 变更记录](../../../../CHANGELOG.md) · [仓库首页](../../../../README.md)
