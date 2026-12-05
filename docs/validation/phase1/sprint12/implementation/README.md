# Sprint 12 第二次实现评审

产品基线为 `abd3da2`。依赖裁决见 `ab247b3`，温冷发布、段包与公开接口见 `bd12a90`，代际与核心列授权见 `4dff6b3`，恢复证书校验见 `b973838` 和 `c6c8da9`。最终验证源码为 `c6c8da93893f559d07349e5690b7db6b49c566d2`。[ADR-020](../../../../adr/ADR-020-Vortex-Iceberg-Lake-and-Bundle-Export.md) · [验收契约](../acceptance-contract.md) · [操作示例](operations.md)

## 产品门禁

| 环境 | 检查 | 结果 |
| --- | --- | --- |
| Windows x64 MSVC | [格式](windows/fmt.txt)、[Clippy 全目标](windows/clippy.txt)、[严格依赖审计](windows/deny.txt) | 各 exit 0 |
| Windows x64 MSVC | [Rust 1.90.0 全工作区构建](windows/msrv.txt)、[关闭 Python 依赖的默认工作区测试](windows/workspace-no-python.txt) | 各 exit 0。测试 310 通过，0 失败，17 项独立专项标记 ignored。 |
| Linux x86_64 glibc 2.28 | [Rust 1.90.0 全工作区构建与严格依赖审计](product-linux.txt) | 两项 exit 0，客机日志记录内容提交、工具链和 RustSec 版本。 |

## 专项复跑

| 专项 | 对照方式与原始记录 |
| --- | --- |
| W1–W4 | 列晋升、区块间迁移、边界值、Arrow 所有权和遥测回读。官方 Vortex 0.69.0 在独立进程中与 Arrow IPC 对照；吞吐与 RSS 分开计量。[温块与读者](warm/README.md) |
| 冷湖发布 | Apache Iceberg Java 1.12.0 固定三表的 E1/E2/E3，分别允许和拒绝读取 Puffin，再对齐事实表、核对 Parquet 实值和行血缘。将源库移除后再从恢复目录重复读回。[源目录](cold/windows/iceberg.log) · [恢复目录](cold/windows/restored-iceberg.log) · [发布故障与 Bloom](cold/windows/storage.log) |
| 权限域与强列 | 两种授权域各有 100 个对象与 110 条可见事实。对同一批发布物分别使用 Iceberg Java 与官方 Vortex 读者核对 4% 长尾、5% 强列、稀疏核心以及全空核心列的披露权限。[Java](cold/windows/core-iceberg.log) · [Vortex](cold/windows/core-vortex.log) · [命令与数据集](cold/README.md) |
| B1–B4 | 空目标恢复覆盖未封段 L0、多段共用 ordinal、双角色历史快照和新撤回。另查恢复证书、外部原始明细、损坏对象及三个真实退出点。[物理恢复](bundle/storage-release.txt) · [授权查询、向量与全文](bundle/authorized-release.txt) · [湖文件恢复](bundle/lake-release.txt) |
| 公开接口 | 本地 CLI、Python、stdio 与 Streamable HTTP 复核记忆与遥测；归档另验作用域、可信批准、取消和重放。[记忆与遥测](bundle/memory-transports-release.txt) · [Python 与 CLI](windows/sdk-archive.txt) · [PGQ/GQL](windows/path-release.txt) |
| 管理动作 | 4 项协议与插件栈测试和 2 项票据边界测试通过，覆盖过期、撤权、同纪元分支换代，以及恢复的幂等重放。[完整命令、用例与退出码](windows/archive-approvals-final-rc.txt) |
| 依赖 | 注册表包 414 → 421，唯一新增的重复版本例外为 `ordered-float@3.9.2`。[精确差量](dependencies.json) |

外部读者代码和依赖锁位于验证目录。产品写出的 VTXF v1 使用 ADR 中列出的标准编码。测试机上的表读取使用显式快照号，Parquet 文件扫描作为另一项交叉检查。发布物的静态文件记录授权时点；在线句柄每次读取复核当前授权。

## 统一 Release 基准

Windows x64 上以种子 42、冻结的 Sprint 10 输入执行 `python benches/run.py --suite all --profile release`。七组均完成，进程 exit 0，总用时 2,390.611 秒（含构建）。从相同提交复跑的参数、数据准备与环境指纹见[入口说明](../../../../../benches/README.md)、[实跑命令](benchmarks/release.txt)和[环境记录](benchmarks/panel/environment.json)。[总结果](benchmarks/panel/summary.json) · [55 份逐组结果与 SHA-256](benchmarks/panel/files.json)

| 工作负载 | 观测结果 |
| --- | --- |
| 带环删改 | 100 个种子，每个 1,000 步，独立全量重算差异 0。[逐步结果](benchmarks/panel/reasoner/edits.csv.gz) |
| 过滤 ANN | 100 万 × 1,024d，四档各 16 个查询，Recall@10 均为 1.000；5% 和 25% 的 scored/visible 分别为 3.753% 和 1.416%。[逐查询结果](benchmarks/panel/ann/queries.jsonl) |
| 崩溃与 MVCC | 2 个真实提交故障点，100,000 次并发变更，跨模态差异与幽灵节点均为 0。[恢复证据](benchmarks/panel/recovery/summary.json) |
| 等 Token QA | 24 个问题，三种检索方法均满足 800 context tokens、1,152 prompt tokens 上限，隐藏或过期证据泄漏为 0。本次未指定本地 GGUF，生成阶段的 EM/F1 未测。[证据分母与模型复跑命令](benchmarks/panel/qa/summary.json) |
| MUVERA / MRL | 冻结盲测五档中，合成与 SQuAD 的最低 MUVERA Recall@10 分别为 0.97891 与 0.97031。SQuAD 的 5% / 25% / 100% 三档 P95 加速为 2.738× / 5.402× / 5.838×。MRL 256 / 512 维最低召回为 0.98047 / 0.98984，全部门槛违例数为 0。[逐档明细](benchmarks/panel/multimodal/summary.json) · [判定](benchmarks/panel/multimodal/gates.json) |
| 记忆与遥测 | 本地栈、替换栈各核验 102 截面与 30,906 个点，旧推导与证明残留均为 0；每组 120,000 个 100 Hz 样本只产生 4 次源事务，无多余或遗漏翻转。[CHK-03](benchmarks/panel/memory/chk03_release.log) · [遥测](benchmarks/panel/memory/telemetry_100hz_release.log) |
| 温冷归档与恢复 | 统一入口重建温块、冷湖并调用两个独立标准读者；段包部分实跑 6 个存储用例与 2 个 SDK 恢复用例。[归档结果](benchmarks/panel/archive/summary.json) · [冷湖读回](benchmarks/panel/archive/cold.log) · [温块读回](benchmarks/panel/archive/warm.log) |
