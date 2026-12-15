# Sprint 16 · 0.4.0 本地二审

[ADR-024](../../../../adr/ADR-024-Authorized-View-Caching-and-Retrieval-Optimization.md) · [机器回执](receipt.json) · [复核脚本](verify.py) · [升级说明](../../../../migration-v0.4.zh-CN.md)

源码提交 `e0f6b2b04c5c2104a8d99e70be4a9acfd90ee611`。评审范围是本机 Windows x64 MSVC。没有推送、托管构建、PR、标签或发布。此机没有 Docker、Podman、可用 WSL 发行版或在用的本地 Linux 虚拟机，[探测记录](platform.txt)中 WSL 仅有启动器。本轮没有 Linux、ELF 或 manylinux 结果。不得把 Windows 或早期版本的记录当成本轮 Linux 结论。

## 可复核结论

| 观测 | 结果 | 明细 |
|---|---|---|
| 六轮非干扰 | 18,432 次 Q1、1,728 对 Q5，差异均为 0 | 下表与[逐轮重跑](rounds.py) |
| D2 旧版、关闭、仅闭包、全开 | 每臂 108 格 × 100 次及 900 对，温命中配对 P50 为 0.0182 / 0.0181 ms | [方法和完整分母](methods.md) · [分位数](matrices.json) |
| C2 10K Turtle | 旧版及本版 wheel 各 726 次结果相同，温点查 P50 静态 0.155 ms、时态 0.108 ms | [旧 wheel](c2/wheel-old.json) · [新 wheel](c2/wheel.json) |
| 50K 事实 | 默认 10 s 和显式 60 s 各 300 次授权域、100 次全局，0 超时，另验 1 ns 主动中断 | [授权域](c2/stress.json) · [全局](c2/global.json) |
| OntoBench 原始 / 新种子 | 通用提示下三档各 80/80，分跳 30/30、30/30、20/20。每档过期 0/60、泄漏 0/240、正控 40/40 | [完整对照](chain/README.md) · [逐题](chain/cases.json.gz) |
| B4-b E1–E4 | 2,880 次实测，480 个真阳性零漏报，480 个缺席值有 6 个误报。400 次移源探测一致 | [分项成本](lake/README.md) · [原始样本](lake/samples.json) |
| C1 5-bit 与 B3 4-bit MRL | 在各自原题和盲测上，高召回、精确均 1,280/1,280。默认路径仍保留原有近似误差 | [校准、盲测与开销](ann/README.md) |
| 既有检索和写入 | 1M × 1024d 四档各 160/160，10 万次增删、512,000 个状态，0 幽灵。MUVERA 六项 P95 加速 2.787×–6.051× | [ANN](ann/million.txt) · [MVCC](ann/ghost.txt) · [MUVERA](ann/speed/status.json) |

**解读。** D2 的单独闭包缓存仍花费时间生成可见投影。全开复用完整、授权且计费的投影，默认不启用。C2 的全局旁路和冷填充仍可能耗时数秒，成功样本不能保证任意 50K 图都不超时。E4 首次固定 34.31 ms，缺席热探测 P95 0.165 ms，原 API 25.155 ms。命中后需要精读，P95 0.738 ms 高于直接扫描的 0.573 ms。ANN 高召回全扫量化码，精确路径读取全部获权原向量。窄过滤三格精确 MaxSim 更快。

**多跳归因。** 同一个原始题集，无提示沿用旧选择，三档 Complete 均为 30/80。盲测无提示为 29、30、30。改进依赖可见 Schema 与问题匹配得到的链提示。三档采用 256 / 512 / 1,024 的模型分词预算。只测证据完备性，未进行模型生成。M24 词表缺失，未测。Qwen 词表核对 1,440 条。512 档首轮温命中 P50 为 6.65 / 9.35 ms。首轮盲测 1,024 档为 12.42 ms。追加交替顺序后的四轮合并温 P50 为原题 6.82 / 7.46 / 9.09 ms，盲测 7.16 / 7.75 / 9.60 ms。10,080 条额外输出在非计时字段上相同。包含首次填充、并行编译或观察尾延迟时会超过 10 ms。保留[首轮](chain/results.json)与[合并分布](chain/pooled.json)。

## Windows Release 制品

| 本地制品 | SHA-256 |
|---|---|
| `ontobase.exe` | `6919b18ec045340590666ac1e9a40ee85d9e18f37b9d716ce7fddaab1a18438e` |
| `ontobase-0.4.0-cp310-abi3-win_amd64.whl` | `8cff4e2aaa480189fd262428e5d8684d7be470a380adc71582304a6f38d79fa4` |

## 安全与一致性

每轮复用原始断言和时间边界。Q1 各含 Global 1,536 与 AuthorizedDomain 1,536 次。Q5 仅在授权域执行，包含 2,049 条隐藏记录与候选上限 2,048。受冲突规则约束的全局时点查询验证零缓存准入。全历史按片构图，不断言存在永久投影命中。

| 轮次 | Q1 | Q5 |
|---|---:|---:|
| 冷准入 | [3,072 / 0](cold-rdf_differential-6692cddd23bee3a7.txt) | [288 / 0](cold-rdf_noninterference-a73b10fa220a58f6.txt) |
| 温命中 | [3,072 / 0](warm-rdf_differential-6692cddd23bee3a7.txt) | [288 / 0](warm-rdf_noninterference-a73b10fa220a58f6.txt) |
| 逐出 | [3,072 / 0](evict-rdf_differential-6692cddd23bee3a7.txt) | [288 / 0](evict-rdf_noninterference-a73b10fa220a58f6.txt) |
| 大小预算交错 | [3,072 / 0](budget-rdf_differential-6692cddd23bee3a7.txt) | [288 / 0](budget-rdf_noninterference-a73b10fa220a58f6.txt) |
| 并发同键 | [3,072 / 0](concurrent-rdf_differential-6692cddd23bee3a7.txt) | [288 / 0](concurrent-rdf_noninterference-a73b10fa220a58f6.txt) |
| 撤权轮转 | [3,072 / 0](rotate-rdf_differential-6692cddd23bee3a7.txt) | [288 / 0](rotate-rdf_noninterference-a73b10fa220a58f6.txt) |

测试覆盖强制相同摘要但身份不同、租户和权限标签、变更提交与规则、隐藏写、分支代际、历史保留线、超配额、排队取消与准入前遗弃、What-If / proposed 不填充、过期时点、轮转失效和旧插件无域旁路。保留 SPARQL 的 14 个负语法分支、时态 OPTIONAL、双侧 CONSTRUCT、空白节点与证据断言。授权域门禁限定可见输出字节，不声称没有时序侧信道。

## 归档与再现

- [Git 审计](audit.json)及[冻结清单](freeze.json)分别按 `6db40c2`、`8289dfee` 和 ADR-023 对照。103 个既有结构体加 1 个六字段 Builder，10 个 Trait、29 个枚举、122 个方法及包含的 v0.2 110 个既有方法都保留。另与 v0.3.1 的 126 个方法逐一比对。生产 Rust 新增行无 `unsafe`、`.unwrap()`、`.expect()`。唯一新增的可选推理固定方法默认返回 `None`。
- [格式](fmt.txt) · [Clippy](clippy.txt) · [严格 deny](deny.txt) · [MSRV](msrv.txt) · [无 Python 工作区](test.txt) · [检索 Release](chain/query-tests.log) · [升版前独立日志](before-version/test.txt)。先完成引擎与同源性能实验，再升版。性能记录含升版前字段，升版提交未修改产品 Rust 源码。升版后重跑工作区与最终 wheel 检查。五项退出码均为 0。工作区 374 项通过，0 项失败，18 项标记为 ignored，未计入通过数。Release 检索专项另有 9 项通过。
- [Windows 制品](windows-checks/v04/checks.json) · [CLI](cli-build.txt) · [wheel](wheel-build.txt) · [PEP 561 与四方版本](windows-checks/README.md) · [U1–U7 与能力负例](upgrade/README.md)。仅登记本地构建摘要，不在仓库分发二进制。
- [11 包记录](packages/results.json) · [来源与 SHA-256](packages/source.json) · [Cargo 验证](packages/archives.txt) · [解包全目标](packages/unpacked-tests.txt)。[初次沙箱错误](packages/first-sandbox.txt)出现在 Cargo 解包临时注册表时，实物和索引哈希一致。复跑使用可写 Cargo 缓存、同一离线命令和相同源码。
- [CycloneDX 1.5](../../../../../release/v0.4/sbom.cdx.json) · [锁定归档 421/421](../../../../../release/v0.4/license-check.json) · [保留目录前](assets-before.json) · [保留目录后](assets-after.json)。7 个保留目录与 2 个裸金属归档合计 22,117 文件、14,593,333,010 字节。核对相对路径、长度、修改时间及内容 SHA-256，逐项未变。Sprint 10 的 38 文件单独核验。原始日志将本机路径前缀替换为占位文字。回执对文本按 LF 计算 SHA-256，对压缩文件按原始字节计算。

从检出树根目录用 Python 3.11+ 执行下面的只读复核。需要保留本地 Git 历史和基线对象。附加的 `--replay-chain` 需要同机只读归档、词表以及临时解包空间，详见[分词说明](chain/README.md)。

```powershell
$p = 'docs/validation/phase2/sprint16/product'
python -B "$p/verify.py"
```

重跑构建时应显式设置独立的 `CARGO_TARGET_DIR`。本轮为 `target/s16-build`。测试使用 `PYO3_NO_PYTHON=1` 且移除 PATH 中 Python。打包使用 `python release/package_check.py --offline --output <logs> --target-dir <build>`。清理构建物前另用 `verify.py --archives <build>/package` 复读 11 份实际归档。机器回执只包含当前可追溯实测，未涉及托管发布。
