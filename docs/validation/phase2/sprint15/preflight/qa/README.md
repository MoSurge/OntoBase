# Sprint 15 · CPU GGUF 原生生成探针

基线为 `eca77b31858b80e72f190968f5de510be74b5d76`。权重在首次查看这组模型输出前选定。Qwen 官方的 1.5B Instruct、Q4_K_M 量化文件为 1,117,320,736 字节；上游 LFS 指针固定 SHA-256 为 `6a1a2eb6d15622bf3c96857206351ba97e1af16c30d7a74ee38970e434e9407e`。该尺寸适合单线程 CPU 探针；许可来自该具体仓库的 Apache-2.0 文件。[模型与后端清单](model.json) · [官方模型固定提交](https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct-GGUF/tree/91cad51170dc346986eccefdc2dd33a9da36ead9) · [权重许可证](https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct-GGUF/blob/91cad51170dc346986eccefdc2dd33a9da36ead9/LICENSE)

## 六题实测

i5-13500H、31.73 GiB RAM、Windows x64、CPU 单线程。原版 CI 档跑完 6 题 × 3 路，墙钟 193.624 秒，其中 18 次生成调用合计 178.087 秒。检索器在独立输出目录冷编译 34 分 14 秒，随后开始基准计时。冻结样本版本为 `ontobase-grounded-qa-v1`，32 篇正文，5 道有解题，1 道历史无记录题。两座独立数据库在 6/6 次检索中返回相同结果，32/32 个诱饵在特权旧时刻正控中均可见。检索上下文、完整提示和原始生成文本的诱饵命中分别为 0/18、0/18、0/18，单列格式错误原文为 0/9。基准与追加审核均退出 0。[环境](ci/environment.json) · [冷编译](retriever-build.log) · [原始命令输出](ci/run.log) · [独立审核](ci/probe.json)

| 方法 | 证据 P | 证据 R | 可支持覆盖率 | EM | F1 | 弃答 | invalid_format | unsupported_answer_proxy |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| vector | 7/18 | 7/8 | 4/5 | 1/6 | 1.0/6 | 0/6 | 4/6 | 2/2 |
| k_hop | 7/12 | 7/8 | 4/5 | 2/6 | 2.0/6 | 0/6 | 2/6 | 3/4 |
| ppr_pcst | 7/12 | 7/8 | 4/5 | 2/6 | 2.0/6 | 0/6 | 3/6 | 2/3 |

证据 P 的分母为入选证据篇次，R 的分母为三路各自所需的证据篇次。EM/F1 为每条原始返回计分后求和再除以全部 6 题。代理指标以合法且非空的回答为分母，同时检验答案精确匹配和正确证据引用。本轮每路有 1 道无解题，没有返回格式正确且值为 JSON `null` 的弃答。[三路完整计分](ci/qa/summary.json) · [18 条原始提示、证据、生成与逐例得分](ci/qa/cases.jsonl)

| 问题 ID | vector（秒） | k_hop（秒） | ppr_pcst（秒） | 三路合计（秒） |
| --- | ---: | ---: | ---: | ---: |
| wiki-01 | 16.427 | 11.795 | 5.415 | 33.638 |
| wiki-03 | 18.458 | 4.347 | 2.718 | 25.524 |
| wiki-05 | 18.257 | 7.020 | 16.567 | 41.845 |
| memory-01-past | 11.854 | 7.600 | 4.621 | 24.075 |
| memory-01-current | 12.314 | 8.614 | 6.711 | 27.638 |
| memory-01-unrecorded | 18.030 | 5.313 | 2.024 | 25.367 |

UTF-8 计量的上下文为 540–690 字节，完整提示为 786–963 字节。GGUF tokenizer 的上下文为 290–329 token，实际提交给后端的提示为 357–402 token，生成长 18–96 token。两个 tokenizer 在 18/18 个样本上均满足 800/1,152 上限。三路共享一个模型实例，按冻结顺序运行，时间含模型的前缀复用及宿主调度。[逐例耗时、token 数、结束原因及内容摘要](ci/timings.jsonl)

## 严格格式与首审选项

18 条原始输出中有 9 条未通过原有格式契约。5 条带 Markdown JSON 围栏，同时将证据 ID 写成数值。另 4 条触及 96 token 输出上限，停在未闭合的证据数组中。所有原文和全部失败样本均保留在分母内；没有执行去围栏、修复 JSON 或改写引用。合法输出中仍有引证缺失或答案不匹配，因此格式通过率与内容正确率需要分别报告。[原始行记录](ci/qa/cases.jsonl)

1. 可按现有 raw completion 照原样跑完整 24 题 × 3 路，直接延续此处的主指标与所有失败分母。
2. 建议保留上述主指标，并在批准后预注册一组独立的模板敏感性对照。只把相同的完整指令、问题和证据文本放入官方 GGUF 聊天模板的一条 user 消息，固定模板摘要、顺序、模型、采样与 96 token 上限。将角色标记等开销计入 1,152 token 完整提示预算，同时保留 800 token 证据上限及双套 tokenizer 检查。两组各自公布 72 条原文与全部分母，以检验模板对遵循格式与引用质量的影响。任何超预算样本按预注册规则显式报错。

本次首审实测范围为原版 CI 的 18 条。完整 72 条、模板效果以及不同模型的差异仍待后续实测。

## 冻结口径

本机对模型和后端 wheel 分别重算 SHA-256，均与发布者记录一致。独立 CPython 3.13.2 环境只安装六个评测依赖；实际加载的 CPU 后端报告 AVX2、F16C 与 FMA。模型词表采用 Qwen2 预分词，GGUF 内含 2,509 字节聊天模板。原生探针使用冻结脚本的直接 token 输入。[安装文件摘要与版本](installation.json) · [从本地 GGUF 读取的元数据和模板指纹](gguf-metadata.json)

从公开仓库的原有六题 CI 分支按原序执行三个检索方法，固定 seed 42。带诱饵和无诱饵的真实引擎各构建一座库；逐题核对同一可见快照、完整检索结果和权限裁剪，另以特权身份及指定旧时刻验证诱饵可见。每路参考上限为 800 个 UTF-8 字节的上下文与 1,152 个 UTF-8 字节的完整提示；GGUF 自身 tokenizer 对实际上下文和提示另计数并检查相同上限。模型接收原脚本构造的 prompt token IDs，答案和必需证据集合只用于事后计分。原脚本以 1 个推理线程、1 个批次线程、0 个 GPU 层生成；温度 0、top-k 1、seed 42、每题每路最多生成 96 个 token。[基准入口](../../../../../../benches/run.py) · [检索、提示、严格解析与计分](../../../../../../benches/grounded_qa.py)

计时观察器仅在子进程的 `generate` 调用和返回时取单调时钟，记录 case、方法、序列化提示和原始回答的 SHA-256、实际生成 token 数与结束原因。每题时间为三次调用之和，包含 tokenizer、推理与原脚本计分；总基准墙钟另计引擎检索、权重载入和进程开销。原始返回必须是单一 JSON 对象，恰含 `answer` 和 `evidence`。整段无法解析的返回在所有题目的 EM/F1 分母内得 0。合法的 `answer:null` 单计为弃答。缺乏证据或答案不匹配的代理指标以合法非空回答为分母，分母为零时输出 null。[计时观察器](timer/sitecustomize.py) · [汇总及独立泄漏检查](run_probe.py)

## 在独立环境复跑

在仓库根使用 Python 3.13 x64 创建专用 venv，根据 `model.json` 下载官方 CPU wheel 和模型并校验 SHA-256，再在此 venv 安装 wheel。Cargo 使用锁定缓存离线构建实际检索器，目标目录为 `target/s15-qa/cargo`。传入任意新的空输出目录；本地模型文件由 `--model` 显式指定。

```powershell
py -3.13 -m venv target/s15-qa/venv
$packages = (Get-Content -Raw docs/validation/phase2/sprint15/preflight/qa/installation.json | ConvertFrom-Json).packages
$packages | ForEach-Object { '{0} @ {1} --hash=sha256:{2}' -f $_.name, $_.url, $_.sha256 } | Set-Content -Encoding ascii target/s15-qa/win-cp313-requirements.txt
target/s15-qa/venv/Scripts/python -m pip install --no-index --only-binary=:all: --require-hashes -r target/s15-qa/win-cp313-requirements.txt
target/s15-qa/venv/Scripts/python docs/validation/phase2/sprint15/preflight/qa/run_probe.py --profile ci --model target/s15-qa/pinned/qwen2.5-1.5b-instruct-q4_k_m.gguf --output target/s15-qa/replay
```

计时驱动调用 `benches/run.py --suite qa --profile ci --seed 42 --qa-model MODEL --output OUTPUT`，随后将 18 条观测与原脚本输出的 `cases.jsonl` 按 case、方法及字节摘要逐项联结。权重、venv、Rust 构建缓存与准备下载时的临时文件均保存在 Git 忽略目录。

独立泄漏检查逐行检查检索上下文、送入模型的提示和完整原始 completion，另对所有格式不合法的 completion 单列分母。匹配对象包括任意 `CANARY` 子串、`HIDDEN<序号>` / `EXPIRED<序号>` 文档 ID，以及实际诱饵节点 ID 的十进制和 16 位十六进制表示，忽略大小写。检索阶段另由原脚本验证获权文档与图边端点全集，因此检索事实和模型输出字符串分别有自己的分母。
