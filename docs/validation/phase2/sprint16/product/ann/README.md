# ADR-024 · 密集向量检索复核

Windows x64 MSVC，Rust 1.90.0 Release，seed 42。试验在版本号升级前的本地产品代码上完成。测试驱动位于 [sprint16_ann.rs](../../../../../../crates/ontobase-segment/tests/sprint16_ann.rs)。[核验入口](verify.py) 只读取仓内证据，重新检查每题有序 Top-10、分母、计分上限、耗时分位数及既有负载的逐行对照。

## 10K × 768 满可见

C1 为 5-bit Dense、归一化 SquaredL2，B3 为 4-bit MRL、768 维 Cosine。两臂均先编码 OSEG rev 3，再打开槽。每题独立用标量 f64 在 10,000 个原始向量上求真值，同分取小行号。每种选项预热 20 次，随后轮换顺序，每题计一次检索调用，真值计算和建图在计时外。

- **默认**保持 MaskedWalk、8,192 次计分上限与原有导航，满可见并不保证精确命中。
- **高召回**调用方显式给出 10,000 次计分和 32 次精排预算。逐行扫描获权量化码，按估算值选短名单，再按全维原始值精排。此次去除了导航遗漏，量化误差仍可能排除真值。此选项不依赖入口、工作束或邻接表，既有导航参数未调优。
- **精确**必须显式容纳 10,000 条获权原向量。单槽及整快照跨段与 L0 的预算不足均返回错误。旧入口和 OSEG 格式保持不变。

[校准记录](calibrate.txt) 在原冻结前 32 题上，从 32、64、128 中选择两臂均找回 320/320 的最小精排上限 32。选定后才生成[新盲测](blind.txt)。从 SQuAD v1.1 dev 的同一文档集合中，排除原 160 题 ID 和同文本，按 SHA-256(`sprint16-ann-blind/42/` + ID) 排序再按问题文本去重，取前 128 题。固定 Nomic ONNX 版本、原文档与查询散列、新问题 ID 和编码 SHA-256 见[汇总](summary.json)和[编码记录](encoder.txt)。[原 128 题回归](regression.txt)和新盲测的每个分母均为 128 × 10。

| 模式 | 原题命中 | 新题命中 | 原题 P50 / P95 ms | 新题 P50 / P95 ms | 峰值工作集 B |
|---|---:|---:|---:|---:|---:|
| C1 默认 | 1,236 | 1,223 | 4.425 / 13.367 | 3.931 / 30.922 | 124,047,360 |
| C1 高召回 | 1,280 | 1,280 | 1.883 / 10.063 | 1.832 / 10.976 | 123,981,824 |
| C1 精确 | 1,280 | 1,280 | 3.893 / 19.039 | 3.523 / 24.328 | 124,112,896 |
| B3 默认 | 1,255 | 1,251 | 2.789 / 10.003 | 2.726 / 13.582 | 121,458,688 |
| B3 高召回 | 1,280 | 1,280 | 1.438 / 4.358 | 1.453 / 3.720 | 121,454,592 |
| B3 精确 | 1,280 | 1,280 | 14.636 / 44.824 | 13.494 / 44.389 | 121,487,360 |

主测期间同机有并行编译，延迟尤其是 P95 受调度竞争影响，不据此承诺加速比。[独立内存复测](memory.json) 对每臂每模式新建一个进程，使用 Windows `PeakWorkingSetSize`，包含加载及构图，256 条有序响应均与主测一致。内存数值不能解读为单次查询的额外分配。

## 导航参数单因素诊断

[独立副本实验](ablate.py) 仅用 32 道校准题。只在临时源码副本对两个静态常量加观测开关，其他选项直接使用已有预算，默认 128 行精排。每次单独改变一个因素，不计时、不反向调整主试验参数。[逐题记录](ablation.txt) 对照同一份独立真值。

| 单项设置 | C1 命中 / 320 | B3 命中 / 320 | C1 计分次数 | B3 计分次数 |
|---|---:|---:|---:|---:|
| 默认导航 | 306 | 311 | 159,052 | 227,646 |
| 附加分层入口上限 64 → 16 | 306 | 311 | 158,739 | 227,394 |
| 工作束宽 768 → 384 | 299 | 309 | 102,797 | 215,706 |
| 链接上限 65,536 → 16,384 | 306 | 310 | 159,052 | 222,752 |
| 计分上限 8,192 → 4,096 | 306 | 289 | 131,072 | 131,072 |

原导航缩小工作束时两臂均有损失，降低计分上限对 B3 影响更大。全码臂另外单独对照精排上限 32、64、128，每臂每档均为 320/320。结论仅适用于本面板，不推出量化搜索对任意语料都有满召回。

## 既有工作负载

[默认检索功能回归](functional.json) 重新生成五个 OSEG 槽与获权掩码，以冻结的独立 f64 全库真值排序。每槽每档 128 个不同查询，共 3,200 次新观察。逐行核对 [Sprint 15 五轮记录](../../../sprint15/product/benchmarks/multimodal/) 共 16,000 行。20 个字段包括召回分子、真值顺序、输出顺序、整条候选序列、计分和链接计数、路由、精排数、逻辑原始字节量。槽摘要、请求预算、参数和区块字节数也相同。MUVERA 延迟另在下节独立测量。表中是命中数，每格分母 1,280。每个目录含执行日志与无表头 `observations.tsv.gz`，列名见 [regress.py](regress.py) 的 `FIELDS`。

| 面板 | 0.5% | 1% | 5% | 25% | 100% | 粗排字节 |
|---|---:|---:|---:|---:|---:|---:|
| [SQuAD MUVERA](real-multi/run.txt) | 1,280 | 1,280 | 1,250 | 1,245 | 1,242 | 41,120,000 |
| [合成 MUVERA](synthetic-multi/run.txt) | 1,280 | 1,280 | 1,280 | 1,280 | 1,253 | 82,240,000 |
| [MRL 768](real-768/run.txt) | 1,280 | 1,280 | 1,280 | 1,280 | 1,255 | 5,280,000 |
| [MRL 256](real-256/run.txt) | 1,280 | 1,280 | 1,280 | 1,280 | 1,255 | 1,440,000 |
| [MRL 512](real-512/run.txt) | 1,280 | 1,280 | 1,280 | 1,280 | 1,267 | 2,720,000 |

[1M × 1024d](million.txt) 在 0.5%、1%、5%、25% 分别命中 160/160。5%、25% 的 scored/visible 分别为 29,983/800,000 与 55,696/4,000,000。[跨模态 MVCC](ghost.txt) 50,000 次插入与 50,000 次删除，4 写 2 读、2,000 个写入快照、33 次发布，共 512,000 个节点状态，零差异、零幽灵。[单元测试](unit.txt) 验证掩码、两个硬预算、跨段全局并列、历史片段与 L0 抑制。

## MUVERA 与优化精确 MaxSim 实测

[独立计时](speed/run.txt) 按 [Sprint 10 原协议](../../../../phase1/sprint10/preflight/benchmark-contract.md) 单线程串行运行，暂停本项目其他重型构建与计时任务。每档预热 16 次，再交替执行 128 题 × 5 轮，按 640 样本的第 608 小值计算 P95。用同一机器、同一索引和同一获权掩码，比较从构建查询到返回有序结果的全程耗时。两库均保持原版参数，使用原版门禁。两套 [12 个输入文件](speed/inputs.json) 与[复跑后](speed/after.json)和 Sprint 15 的摘要一致。环境记录中的 Git 头为计时开始时的工作树，复用的 Rust 1.90.0 Release 测试二进制以 `inputs.json` 中的独立 SHA-256 为准。

| 数据 | 选择率 | MUVERA P95 ms | 穷举 P95 ms | 加速比 |
|---|---:|---:|---:|---:|
| 合成 | 0.5% | 1.522 | 1.419 | 0.932× |
| 合成 | 1% | 2.744 | 2.414 | 0.880× |
| 合成 | 5% | 3.407 | 11.096 | 3.257× |
| 合成 | 25% | 14.881 | 51.348 | 3.451× |
| 合成 | 100% | 33.027 | 199.834 | 6.051× |
| SQuAD | 0.5% | 4.465 | 4.456 | 0.998× |
| SQuAD | 1% | 9.933 | 10.821 | 1.089× |
| SQuAD | 5% | 14.926 | 41.606 | 2.787× |
| SQuAD | 25% | 35.847 | 193.416 | 5.396× |
| SQuAD | 100% | 128.495 | 762.695 | 5.936× |

极窄过滤下穷举在三格更快。要求 ≥2× 的 5%、25%、100% 六格均达标，十格召回均 ≥0.95。独立核对两库共 6,400 行，精确 Top-10 顺序与独立 f64 参考无偏差。完整明细见[合成](speed/synthetic-multi/README.md)与[SQuAD](speed/real-multi/README.md)，含两侧原始字节、精排与 RSS。原始 Windows 电源方案输出保留控制台编码，GUID 为 `381b4222-f694-41f0-9685-ff5bb260df2e`。

## 复跑

仓库根目录，使用全新临时输出目录。预置只读 Sprint 10 语料、模型与编码环境。Windows 内存采样使用 CPython 3.13。

```powershell
$env:CARGO_TARGET_DIR = "$PWD\target\s16-build"
$env:CARGO_INCREMENTAL = '0'
$p = 'docs/validation/phase2/sprint16/product/ann'
$t = 'target/s16-ann'
python -B "$p/verify.py"
cargo +1.90.0 test --release --locked --offline -p ontobase-segment --lib
cargo +1.90.0 test --release --locked --offline -p ontobase-segment --lib filtered_recall_1m_1024d -- --ignored --nocapture
cargo +1.90.0 test --release --locked --offline -p ontobase-storage-local --test multimodal hundred_thousand_concurrent_multimodal_mutations -- --ignored --exact --nocapture
$build = cargo +1.90.0 test --release --locked --offline -p ontobase-segment --test sprint16_ann --no-run --message-format=json
$exe = ($build | ConvertFrom-Json | Where-Object { $_.target.name -eq 'sprint16_ann' -and $_.executable }).executable
& '..\Archive\OntoBase-paper-assets\sprint10\onnx\Scripts\python.exe' -I -B "$p/measure.py" --exe $exe --scratch "$t/blind" --output "$t/panel"
python -B "$p/regress.py" --scratch "$t/replay"
python -B "$p/memory.py" --scratch "$t/peaks" --blind "$t/blind/mrl-query.f32"
python -B "$p/ablate.py" --scratch "$t/abl"
$build = cargo +1.90.0 test --release --locked --offline -p ontobase-segment --test sprint10_retrieval --no-run --message-format=json
$exe = ($build | ConvertFrom-Json | Where-Object { $_.target.name -eq 'sprint10_retrieval' -and $_.executable }).executable
python -B "$p/speed.py" --exe $exe --scratch "$t/speed"
python -B "$p/verify_speed.py" "$t/speed"
```

两项独立驱动使用同一 Rust 1.90.0 的 Release rlib。可传 `--rlibs SEGMENT ID TRAITS` 指定已构建的三个后缀，本次为 `f86ba2022b872a7c db4dd1a86b019e68 2568769a8689a0e8`。复跑不同版本号或编译器时应让 Cargo 自动解析。
