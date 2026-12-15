# Sprint 16 · 阶段 0 预研证据

[ADR-024 首审提案](../../../../adr/ADR-024-Authorized-View-Caching-and-Retrieval-Optimization.md) · [查询与授权审计](query-audit.md) · [多跳归因](multihop/README.md) · [冷湖、ANN 与 Python](lake-ann-python.md)

## 基线和证据边界

2026-12-15，从干净的 `develop` 创建本地 `feat/sprint16-v04-perf-retrieval`。任务中的 develop 字符串有 41 位。实际远端 `refs/heads/develop`、本地跟踪引用和本地 develop 一致，均为 `31bfbb0e6e9035d3da566ae244eba11c153e79ea`。其树 `aa48a0a0e6cc1b0b6a6318fb351799d9ec6d876e` 与 `8f1efe0be15ce6672d6c325d45fa3e5b686abf43` 相同。没有改产品或重新构建工作区。

| 证据 | 分母与复核结论 |
|---|---|
| [query-audit.md](query-audit.md) | Stage 1 D2 108 格共 10,800 次，C2-a 每格 100 次。Stage 2 只取每题一行，240 题中推得 84.91 亿次授权域行检查 |
| [timing.json](timing/timing.json) | Windows 冻结库，4 组各 2 次预热、10 次实测。P50/P95 的两项数组单位 ms，逐次原始计时单位 ns |
| [multihop.json](multihop/multihop.json) | `cases.Q041` 到 `cases.Q120`，240 棵树、720 条模型输入前缀。三档各有 50 题失链，候选图与模型截断未新增损失 |
| [ann/replay.json](ann/replay.json) | 两臂各 128 × 10,000 个量化距离，3,200 次短名单顺序校验。B4 保留两台机器各 2,880 次的逐格统计，不将固定模拟作为生产接口实测 |
| [assets.json](assets.json) | 7 个保留目录和两个裸金属归档。诊断期间只读。前后两次清单比较相等，共用这一份期望清单。Sprint 10 独立清单 38 文件，SHA-256 `03f2e95f3a38666b016fdaf816bdbf5e4fe084b17dfac9575e3f66f303211485` |

`guard.py` 对每棵树按相对路径、长度、修改时间 ns、文件 SHA-256 做排序后哈希，对保留目录还比对 Stage 2 的 `local-after.json`。这是原机校验，复制到不同时间戳的磁盘会失败。Sprint 10 另用 Sprint 15 的冻结算法。原归档只读，未重新运行远端服务器、LLM 或发布流程。

## 本机公开 API 切分

[测量入口](timing/timing.py) 与 [Rust 探针](timing/timing.rs) 在工作区构建图之外。Windows 11 x86_64 MSVC，rustc 1.90.0，`-C opt-level=3 -C debug-assertions=no`，链接原 Exp D Release rlib，单线程 Tokio，seed 42。JSON 保留 CPU、工具链、8 个直接链接库的摘要、生成器与输入摘要。原始 rlib 的身份按本机归档文件指纹固定，不声称已由源码重新构建。首轮链接缺少 native 搜索目录，补读已有 build 输出的 `rustc-link-search=native` 后完成测量。该问题发生在采样前。

D2 直接包含冻结 `d/src/read.rs`，调用原 seed 和 Native 点查，按相同低权读者在 T=42 打开。C2 通过原生成器生成与 Stage 1 摘要相同的 default/private Turtle，在空库定义同一 schema 并导入，重开后取 `cohort()[721]` 成功锚点，T=6 全局、T=10 授权域。SPARQL 调用 Rust 入口，沿用 `ReasoningBudget::default()` 的 512 MiB，并非原 D2 的 1 GiB，也不含 C2 wheel 的 Python 开销。各次必须返回 1 行。C2 的 `native_point_ns=0` 是未测占位，不是零延迟。

| 直接路径 P50 ms | 获权根 | 打开 RDF 会话 | 物化 | 释放会话和结果 | Native 点查 | SPARQL 点查 |
|---|---:|---:|---:|---:|---:|---:|
| D2 隐藏 0% | 120 | 1.813 | 134.221 | 32.288 | 177.901 | 226.699 |
| D2 隐藏 90% | 120 | 1.886 | 136.018 | 29.908 | 163.573 | 212.470 |
| C2 全局 T=6 | 2,040 | 24.626 | 5.979 | 0.495 | — | 43.137 |
| C2 授权域 T=10 | 1,680 | 21.137 | 4.975 | 0.401 | — | 36.081 |

| 独立公开接口调用 P50 ms | 快照/能力 | 范围扫描 | 逐行授权 | 端点 | 谱系 | 成员与根 | pin | 全投影 | 释放投影 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| D2 0% | 0.019 | 0.215 | 0.748 | 0.162 | 0.616 | 0.151 | 0.369 | 143.551 | 33.966 |
| D2 90% | 0.019 | 0.260 | 0.817 | 0.122 | 0.539 | 0.116 | 0.352 | 135.087 | 32.101 |
| C2 T=6 | 0.017 | 3.825 | 7.881 | 3.107 | 5.772 | 3.760 | 1.777 | 3.434 | 0.114 |
| C2 T=10 | 0.018 | 3.696 | 6.533 | 2.551 | 5.261 | 3.376 | 1.504 | 3.032 | 0.138 |

第二表按阶段分组调用，独立计时，非埋点。每轮断言空段、无存活覆盖、空谱系、成员身份一致，并交叉核对独立投影和正常会话的 stated、closure 与证明头数量。pin 包含检查点、闭包和治理，不能继续分摊冲突隔离 CPU。投影试验对同一固定视图分别请求全部、p2、p3、p7，使用各自预算。在 D2 两档共 24 次含预热的观测中，证明树数依次均为 11,686、0、11,685、1。C2 只测全量与 p3。样本按最近秩取 P50/P95，10 次的 P95 为最大值。受缓存、分配、调度与调用边界影响，各行各列的中位数不能相加减来估计裸金属内部耗时。

[重复运行](timing/repeat.json)使用新的隔离目录，复核增加了输入和依赖摘要断言的入口。两次的输入、直接链接库、48 组对应的候选数、获权数、投影计数和证明树数均相同。第二轮与独立 ANN 复算有时间重叠，仅核对可复现性，不与上表混合统计。

## 复跑

从仓库根用 PowerShell 执行。Python 3.11+，开启断言，`-B` 禁止写入字节码。第一行核验命令仅依赖 Git 历史、标准库和仓库证据。其余需要原机归档。ANN 使用已有 Exp C 环境的 NumPy 2.5.5，不安装依赖。

```powershell
$P = 'docs/validation/phase2/sprint16/preflight'
$A = (Resolve-Path '../Archive').Path
$X = Join-Path $A 'OntoBase-paper-experiments'
python -B "$P/verify.py"
python -B "$P/verify.py" --archive $A
python -B "$P/multihop/replay.py" "$X/baremetal-stage2" --verify
& "$X/exp-c/venv/Scripts/python.exe" -I -B "$P/ann/replay.py" --archive $A --verify
python -B "$P/guard.py" "$P/assets.json"
```

复测耗时需原机 Rust/MSVC 及原 Exp D Release 缓存。只在新的、被忽略的 `target/s16-*` 下创建隔离数据库、生成输入、可执行文件和新的 `timing.json`。换机器不应期望耗时或二进制哈希相同。不要用新计时覆盖本次证据。

```powershell
$run = "target/s16-repro-$([guid]::NewGuid().ToString('N'))"
python -B "$P/timing/timing.py" $run --archive $X
python -B "$P/guard.py" "$P/assets.json"
```

阶段 0 的判据为上述核验退出 0、原始记录可复算、原资产零变化及 Git 差异仅限本 ADR 与预研目录。未运行 v0.4 的产品门禁或性能验收，提案阈值仍待审。
