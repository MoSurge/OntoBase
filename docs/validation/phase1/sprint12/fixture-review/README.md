# Sprint 12 分项夹具复审

**冷湖已通过独立表级互读，严格审计仍有一项待裁决。温层的最小无压缩 Vortex 子集通过双平台构建、官方读者及原策略审计。** 本轮基线为 PR #26 合并提交 `abd3da2c31f9e074b02440e621856ee33c423d7e`，包含 Wasmtime 36.0.24。首审材料来自 `4c692fb`，迁入提交为 `732dde7`。两份完整隔离工作区都沿用基线产品锁和策略，再各自添加一个探针成员。RustSec 数据库使用 `7720381ba9643c278c87f0a39c94c5e129d1522d`。产品接入等待本次复审批复。[ADR-020](../../../../adr/ADR-020-Vortex-Iceberg-Lake-and-Bundle-Export.md) · [原验收契约](../acceptance-contract.md) · [依赖增量、策略和清单指纹](platform/lock-comparison.json)

| 隔离路线 | Windows x64 MSVC，Rust 1.90.0 | Linux x86_64 glibc 2.28，Rust 1.90.0 | 原策略严格 cargo-deny |
| --- | --- | --- | --- |
| 最小 Iceberg v3 写者，Parquet/Variant 58.4.2 | 构建、写入、独立进程重开均退出 0 | 原生构建、写入、独立进程重开及固定 URI 下 11 个文件的 SHA-256 对拍均退出 0。ELF 最高要求 GLIBC_2.28。 | 两端均退出 **2**。只有 `ordered-float` 重复，advisories、licenses、sources 通过。 |
| 纯 Rust Vortex 文件子集 | 禁用原生源码编译工具后，干净构建、读回、Arrow 所有权与损坏拒绝通过 | 禁用 CC/CXX/clang，原生构建、读回及相同断言均退出 0。ELF 最高要求 GLIBC_2.28。 | 两端均退出 **0**。完整工作区的注册表包为 414 个，新增 0 个。 |

Windows 原基线严格审计也已恢复为 0。Linux 使用原生 Linux 工具链在离线 Debian glibc 2.28 客机运行，ELF 与动态库检查见逐项输出。Windows/Linux 在同一策略和依赖锁上审计；Linux 增加 `--offline --locked` 以固定输入。Linux 原生写者产物取回后由独立 Windows 读进程再次核验。[基线审计](platform/baseline-windows-deny.txt) · [冷湖 MSVC 构建](cold/windows-build.txt) · [冷湖 Windows 审计](platform/cold-windows-deny.txt) · [冷湖 Linux 全日志](platform/cold-linux.txt) · [温层 MSVC 构建](warm/windows-no-native-tools.txt) · [温层 Windows 审计](warm/windows-deny.txt) · [温层 Linux 全日志](platform/warm-linux.txt)

两份隔离工作区的策略文件与同机的产品策略逐字节相同。两份探针锁只在复验目录归档，保留合并基线产品清单。Windows 测量记录包括 Rust/Cargo 版本、目标三元组和三个策略摘要。[Windows 环境](platform/windows-environment.txt)

Linux 的可读日志用摘要标记串口回传的夹具压缩包，完整串口字节也已单独归档，包含原始构建、工具输出、审计退出码及工件传输。[冷湖原始串口](platform/cold-linux-console.txt.gz) · [温层原始串口](platform/warm-linux-console.txt.gz)

## 冷湖如何读到两个快照

在创建的新目录内，Rust 写者写出 format-version 3 的两代 metadata、无压缩 Avro OCF manifest lists 与 manifests、带逻辑 VARIANT 注解的 Parquet、以及注册在快照 202 的 Puffin 文件。表 schema 的字段 10 类型为 `variant`。两代 `next-row-id` 分别为 2、4；数据文件省略物理血缘列，通过 manifest 的分配起点、行位置及序号继承血缘。目录中另放一个格式有效但从未登记的实体 777。[写者及格式范围](cold/README.md) · [规范 URI 的文件指纹](cold/fixture.sha256)

独立 Apache Iceberg Java **1.12.0** 载入 v3 表元数据，用 `newScan().useSnapshot(id).planFiles()` 核对扫描集合，再由 `IcebergGenerics` 显式读同一 snapshot 的 Variant、`_row_id` 和 `_last_updated_sequence_number`。下表为两份原生写者输出都须满足的真值。

| snapshot-id | 实体 / Variant 实值 | 行 ID / 最近更新序号 |
| --- | --- | --- |
| 101 | 11 / STRING `lake`；12 / INT64 `-42` | 0 / 1，1 / 1 |
| 202 | 保留 101 的两行；21 / VARIANT_NULL；22 / BOOLEAN_TRUE | 保留 0 / 1、1 / 1，新增 2 / 2、3 / 2 |

每份表分别从第二代元数据读两个快照，各按允许/拒绝打开 Puffin 两种条件扫描，并从第一代元数据再次读 101。两份合计 **10 次表级读取、0 行或血缘差异、0 诱饵、0 次扫描期侧车打开**。另用官方 Puffin API 解码注册 blob、核对作用域及载荷。这里验证完成的不可变文件；目录 CAS、崩溃发布、三表对齐和 HadoopTables 通过 version hint 发现当前表，仍按实施验收单独核对。[独立读者版本、依赖 SHA、命令和逐行原始输出](table-reader/README.md)

### 唯一待审批的 bans.skip 候选

现行图为 `parquet 58.4.2 → thrift 0.23.0 → ordered-float ^3.0`，解析为 `3.9.2`。基线 egglog 等使用 `5.5.1`。Parquet 已关闭默认 features，thrift 及它对 ordered-float 的依赖均非 optional。本次注册表索引在 `^0.23` 范围只有未撤回的 thrift 0.23.0。两个约束无交集。冷湖完整隔离锁从 414 增至 421 个注册表包。[锁对照](platform/lock-comparison.json) · [Windows 严格审计原文](platform/cold-windows-deny.txt) · [Linux 严格审计原文](platform/cold-linux.txt)

下列条目**仅供复审**，当前 `deny.toml` 继续拒绝此重复：

```toml
# Candidate entry in [bans].skip
{ crate = "ordered-float@3.9.2", reason = "parquet 58.4.2 requires thrift 0.23.0 with ordered-float ^3.0; remove when the approved Parquet/Thrift path no longer needs 3.x or converges with the workspace on one version" }
```

退场判定为删去条目后，两端 `cargo deny check --deny warnings` 同时为 0，且独立 Iceberg 双快照、行血缘、Puffin 忽略对照仍通过。若复审拒绝该精确项，保留冷湖产品锁阻断并等待兼容的上游版本。许可证白名单与 advisory 配置沿用基线。

## 温层可承诺的范围

夹具用基线已有的 FlatBuffers、Arrow 58.4.2 与 BLAKE3 pure 编写 VTXF v1 标准文件的无压缩小子集。真实遥测样例为 5 行 × 4 列，含纳秒边界、u64 最大值和浮点负零；宽对象为 4 行 × 17 列。Windows 和 Linux 分别核对 88 个有类型值，释放原始句柄后 Arrow 数组仍使用文件缓冲的同一地址。首次读入有一次整文件拷贝。每个文件分别拒绝损坏的 magic、错误后记长度、截断和摘要不符的数据位翻转。

官方 Vortex **0.69.0** 作为独立进程打开实际文件并扫描对应列。官方读者与产品依赖分开审计，读者的依赖图不进入两个候选锁。通过范围限于单段、flat layout、非空 struct 与 U64/I64/F64 primitive。稀疏可空列、字符串/嵌套类型、压缩编码、多段布局、TTL 和完整 W1–W4 均需分别扩展验收。[温层夹具与官方读者](warm/README.md)

## 复跑与停审

在仓库根目录用 Python 3.12+ 将任一路线物化到新的空目录。用已归档的精确锁运行 Rust 1.90.0。独立读者在各自目录的说明中列出版本、命令、输入和摘要。[物化脚本](materialize.py) · [Linux 原生命令](platform/run-linux.sh)

```sh
python docs/validation/phase1/sprint12/fixture-review/materialize.py cold target/repeat-s12-cold
python docs/validation/phase1/sprint12/fixture-review/materialize.py warm target/repeat-s12-warm
```

在具有 Rust 1.90.0、cargo-deny 0.22.2 与预取缓存的 glibc 2.28 主机上，可进一步用同一脚本跑原生构建、读回、ELF 和严格审计。以下从仓库根开始，每次使用新的输出目录。

```sh
review="$PWD/docs/validation/phase1/sprint12/fixture-review"
(cd target/repeat-s12-cold && RUSTUP_TOOLCHAIN=1.90.0 S12_CANONICAL_HASHES="$review/cold/fixture.sha256" sh "$review/platform/run-linux.sh" cold "$PWD/table")
(cd target/repeat-s12-warm && RUSTUP_TOOLCHAIN=1.90.0 sh "$review/platform/run-linux.sh" warm "$PWD/files")
```

复审分别裁决冷湖精确重复项与温层子集范围。获批后先实现冷湖三表与温块，再完成段包全新实例恢复、CLI/MCP/Python 及有界路径。统一基准和第二次实施评审完成后，再单独进行 v0.2.0 RC 签发审查。
