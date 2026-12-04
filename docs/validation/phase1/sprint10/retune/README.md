# Sprint 10 · MUVERA 校准与盲测复跑

本次修复基于 `a5f1b0c`。原 SQuAD 5% / 25% / 100% 和合成 100% 的四项召回缺口均保留在[首轮报告](../release/retrieval/README.md)。两轮使用相同的语料、掩码、原始 f32、独立 f64 MaxSim 真值、并列决胜规则与硬阈值。[冻结后的发布口径](../preflight/benchmark-contract.md)

## 单次 Release 盲测

**四项原召回缺口全部关闭，合成语料两档 P95 加速未达 2×。** 每个面板运行 128 个盲测查询、五档业务掩码、五轮 A/B。P95 取每档 640 个延迟样本，按优化穷举 P95 除以检索 P95 计加速。正式面板退出 1。独立 CI 缩比面板退出 0。[退出码](blind/exit.txt) · [判定](blind/gates.json) · [按查询数据与完整测量](blind/README.md) · [缩比 CI](ci/gates.json)

| 选择率 | SQuAD Recall@10 | SQuAD P95 加速 | 合成 Recall@10 | 合成 P95 加速 |
| --- | ---: | ---: | ---: | ---: |
| 0.5% | 1.00000 | 无速度门槛 | 1.00000 | 无速度门槛 |
| 1% | 1.00000 | 无速度门槛 | 1.00000 | 无速度门槛 |
| 5% | 0.97656 | 2.607× | 1.00000 | **1.568×** |
| 25% | 0.97266 | 4.996× | 1.00000 | **1.890×** |
| 100% | 0.97031 | 5.586× | 0.97891 | 5.536× |

合成库 5% 档计分 1,000 行、精排 172 行，检索 / 穷举 P95 为 6.829 / 10.705 ms。25% 档计分 5,000 行、精排 850 行，P95 为 26.884 / 50.812 ms。MRL 256d 与 512d 的最低召回分别为 0.98047 与 0.98984。逐例复核包括正式面板 16,000 组和 CI 80 组，穷举 Top-10 与独立 f64 真值的身份、顺序逐项一致。保留全部原始计时与工作量计数。[逐例文件校验](verified-panels.txt)

## 选型与预算

调参目录只包含每种语料的 32 个校准查询、相应掩码和真值。模型和段上使用同一配置：16 次重复、每次 4 个 SimHash 位、每桶 32 维投影，seed 42，4-bit 内积码。候选上限由可见行数 V 决定：`min(V,clamp(ceil(170×V/1000),172,1536))`，且受调用方预算限制。SQuAD 在 5% 档最多精排 172/500，25% 为 425/2,500，100% 为 1,536/10,000。所选配置在两库五档校准均达到 312/320 或以上。48 组 SQuAD 几何与 29 组合成几何中包含更细分桶的对照。[隔离输入](calibration-inputs.json) · [几何对照](calibration/fde-coverage.md) · [生产校准与各轮得失](calibration/production-runs.md) · [运行盲测前冻结的参数、源码及证据摘要](freeze.json)

全可见的 SQuAD 校准集上，同一 R16/h4/p32 与 C=1,536 的全量 4-bit 穷举包含 318/320 个真值。原导航选中 299/320，新导航选中 313/320，额外遗漏从 19 项降至 5 项。可完整粗扫的可见集只读取获准的量化码；宽档按全维均值选择最多 48 行的微桶，桶内提名后以原始 token 精排。质心和文档码合计最多打分 8,192 次，postings 与图邻接合计最多访问 65,536 次。基于共享段几何的导航只用于具有相应语料授权的执行路径，公共 MCP 逐条筛选获权证据。[真实诊断](calibration/05-micro-r16-h4-p32-ceilings-real/candidate-ceilings.json) · [合成诊断](calibration/05-micro-r16-h4-p32-ceilings-synthetic/candidate-ceilings.json)

`freeze.json` 的源码对象 ID 使用 Git 规范字节。两份最终校准 `summary.json` 的 SHA-256 使用实测机的 UTF-8、CRLF 文件字节；在 LF 检出环境验证这两个哈希时，先将行尾还原为 CRLF。逐查询 TSV 的 SHA-256 针对 gzip 解压后的字节。

## 兼容与本机门禁

| 项目 | 实际结果 |
| --- | --- |
| fmt、clippy、严格依赖审计 | 全部 exit 0。[fmt](gates/fmt-windows.txt) · [clippy](gates/clippy-windows.txt) · [deny](gates/deny-windows.txt) |
| 工作区与 MSRV | workspace 253 passed、0 failed、14 ignored；Windows x64 MSVC Rust 1.90.0 构建通过。[test](gates/test-windows.txt) · [build](gates/msrv-windows.txt) |
| 段兼容与预算 | 10 项修订 3 测试、2 项独立微桶检查及 2 份历史夹具全部通过，覆盖旧参数、低预算和损坏拒绝。[原始输出](gates/segment-slots.txt) |
| 存储与 MCP | Release 存储 3/3、MCP 3/3。用 a5f1b0c 导出的旧定义覆盖热写、分支、重开、压实及历史读取。MCP 在新默认下对拍 L0 和已封段授权结果。[存储](gates/storage-windows.txt) · [六插件与 MCP](gates/mcp-windows.txt) |
| 既有稠密 ANN | 1M × 1024d 四档 Recall@10 各 160/160。5% 与 25% 两档 ACORN-1 的实际计分比例分别为 3.748% 和 1.392%。[Release 输出](gates/ann-1m.txt) |
| 跨模态 MVCC | 4 个写者、2 个读者，50,000 次插入与 50,000 次删除，512,000 次状态比对，0 差异、0 幽灵节点。[Release 输出](gates/mvcc-100k.txt) |
