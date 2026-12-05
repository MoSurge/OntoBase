# Sprint 12 第一次评审 · 依赖裁决与验收入口

第 23–24 周的产品实现与原始日志见[第二次实现评审](implementation/README.md)。以下保留首审与分项夹具的历史结果。

**后续裁决与复验。** 首审已拒绝全量组合，批准三表与段包范围，并要求两条路线先做独立夹具。合并基线 `abd3da2` 上的双平台构建、表级/温层官方读者结果，以及唯一待审批的重复版本条目，见[分项夹具复审记录](fixture-review/README.md)。以下表格保留首审时点的原锁与判定。

评审基线为 Sprint 11 的 `fe1e0f496b57f104d22a3e0941501552ede03901`。本地 `review/sprint12-preflight` 工作树只包含首审材料与探针。**当前没有通过全部门禁的产品依赖组合。** 业务实现、产品锁与防火墙变更等待单独决策。[ADR-020](../../../adr/ADR-020-Vortex-Iceberg-Lake-and-Bundle-Export.md) · [第 23–24 周专项验收](acceptance-contract.md)

## 依赖与格式的实测结论

| 范围 | 实测 | 裁决 |
| --- | --- | --- |
| 原 Sprint 11 锁 | 本机与独立 Push CI 均报告 Wasmtime 36.0.23 命中九项 RustSec 公告。基线本机严格审计 exit 1，bans、licenses、sources 通过。 | Wasmtime 36.0.24 的隔离验证与 Sprint 11 单独修复已获授权。本表保留原锁实测。 |
| 完整 Rust 集成候选 | Vortex 0.69.0 + Iceberg 0.8.0 + Parquet/Arrow 58.4.2 将基线注册表依赖从 414 增至 660。Windows MSVC Rust 1.90.0 build exit 0；严格审计 exit 7。除基线公告外，新增 2 条 quick-xml 公告、37 组重复和 3 项许可证策略拒绝。 | 停止产品接入。完整 Vortex 与三表 Iceberg 写读没有放行。 |
| 单独的列文件子集 | Arrow/Parquet/Variant 58.4.2 将依赖从 414 增至 421。Windows MSVC Rust 1.90.0 build 和 3 行文件读写均 exit 0；按原策略严格审计 exit 3。 | 用作格式正对照；新引入的一组 ordered-float 重复仍阻断集成。 |
| 格式能力 | Windows 独立 DuckDB 1.5.3 读出 Rust 文件的三种 Variant 实值，外层 field ID 为 10。Apache 官方 355 B Puffin 样例的两项负载、类型引用和偏移验证通过。Iceberg 0.8.0 的 v3 metadata/manifest 可用功能与其 schema 缺 Variant 已按精确上游源码核对。 | 文件级互读成立。带 Variant 的完整 Iceberg v3 表、固定三表快照及 Vortex 文件仍需独立正对照。 |
| Linux x86_64 平台 | 在实际 glibc 2.28 客机执行 Rust 1.90.0。列文件子集 build、写后重读和 Windows 夹具逐字节比较均通过，ELF 引用的最高 glibc 符号为 2.28。完整组合在仅预装 GCC C 编译器的环境调用 `c++` 构建 custom-labels 0.4.6 时失败，退出 101。 | 已证实存在原生 C++ 构建要求。完整组未生成可检查的 Linux ELF，完整组的运行时 ABI 尚未验证。 |

[隔离复跑命令与锁文件](preflight/README.md) · [Windows 构建、审计数据库版本和 PE 链接项](preflight/windows/environment.txt) · [完整包差量](preflight/windows/combined-delta.json) · [完整依赖树](preflight/windows/combined-tree.txt) · [原始审计输出](preflight/windows/combined-deny.txt) · [外部读者实测与固定样本](preflight/standards-support.md)

Linux 客机以相同的 cargo-deny 0.22.2、同一策略和 RustSec 库在离线模式执行了两份锁的严格审计，全量 exit 7、列文件子集 exit 3。其 Vortex 构建链包含 C++ 和 bindgen，Iceberg 链包含 zstd-sys；该目标的候选图没有 openssl-sys。子集生成的是动态链接 ELF，readelf 和 ldd 的输出已保存。全量静态/动态可交付性仍是开放项。[Linux 索引](preflight/linux/README.md) · [MSRV 与 ELF 原始输出](preflight/linux/native-build.txt) · [Linux 严格审计](preflight/linux/strict-deny.txt) · [Sprint 11 Push CI 作业及九条公告编号](preflight/sprint11-push.json)

额外验证了原基线 Windows 默认工作区的无 Python 路径。移除 PATH 中的解释器和启动器，设置 `PYO3_NO_PYTHON=1`，用有限构建并发和本地回环权限离线运行 `cargo test --locked --workspace`，278 项通过、0 失败、16 项按既有配置忽略，退出 0。首次并行构建遇到 Windows 提交内存不足，沙箱内的第二次尝试遇到回环权限 10013；日志保留诊断与成功复跑的边界。此验证使用原产品锁。[无 Python 实测](preflight/windows/baseline-no-python.txt)

## 审批后如何判定交付

1. **第 23 周**先选定可满足 MSRV、双平台及严格审计的本地格式实现。以可被独立读者消费的最小文件/表作为下一次扩写的前提。第一个样例须区分 v3 元数据、登记的数据文件和真正的 Variant 值，且需能读取历史 snapshot。随后实现 Characteristic Set、块内 5% 含等阈值、核心列、Puffin 字段筛选和三表目录原子发布。
2. **第 24 周**对段包执行损坏拒绝、断电与幂等 CAS、新空实例导入及各历史快照查询/推理对拍。冻结两平台 CLI、MCP 与 Python 的管理边界；PGQ/GQL 拟只增有界端点查询，保持旧子集。每个实测均带版本、失败反例和实际分母。[W1–W4、B1–B4 与独立读者口径](acceptance-contract.md)
3. **第二次评审**核验两平台门禁、标准互操作、六插件与 Release 原始结果并停在本地 DCO 评审。**最终 RC**另验两平台单二进制、CPython 3.11–3.15 的 cp310-abi3 wheel、统一基准、各三次五分钟 Quickstart、文档、许可证与 SHA-256。正式签发另需批准。
