# Sprint 13 第一次评审 · 基线与打包预检

本次实测使用 Windows x64 MSVC，源码提交为 `8df9d590f2d1e1b9170ee179339b8642404cc002`。拉取后远端有 `develop`、`main` 两个分支及 `v0.1.0`、`v0.2.0` 两个标签；默认分支为 `main`，其提交 `74bec21` 与 `v0.2.0` 指向相同。开工前本地只有 `main`、`develop` 和一个干净工作树；特性分支直接从该 develop 基线创建。[基线、工具版本与制品摘要](baseline.json)

## 五项本机门禁

| 检查及原始输出 | 命令 | 退出码 | 墙钟秒数 |
| --- | --- | ---: | ---: |
| [Rust 格式](fmt.txt) | `cargo fmt --all -- --check` | 0 | 6.366 |
| [Clippy（全部目标，警告即错误）](clippy.txt) | `cargo clippy --locked --workspace --all-targets -- -D warnings` | 0 | 283.472 |
| [许可证、公告、依赖与来源](deny.txt) | `cargo deny check --deny warnings` | 0 | 131.951 |
| [Rust 1.90.0 工作区构建](msrv.txt) | `cargo +1.90.0 build --locked --workspace` | 0 | 332.153 |
| [无 Python 默认工作区测试](test-no-python.txt) | `cargo test --locked --workspace` | 0 | 315.460 |

默认 Rust 测试汇总为 **310 passed、0 failed、17 ignored**。ignored 数按 Cargo 原样列出。Cargo 子进程设置 `PYO3_NO_PYTHON=1`，清除解释器相关环境变量，并从子进程 PATH 排除含 `python.exe`、`python3.exe` 或 `py.exe` 的目录；三者查找结果均为空。默认 normal/build/dev 边解析到的 PyO3 包为 0。此门禁与第二次评审的已安装 wheel 测试分开计量。[默认特性核对](default-features.txt) · [机器可读门禁结果](gate-results.json)

Clippy 和测试共用新的 stable 构建目录，MSRV 使用独立目录，保留原有 `target/release/`。这三项使用 `CARGO_INCREMENTAL=0`、`CARGO_PROFILE_DEV_DEBUG=0` 和 `CARGO_PROFILE_TEST_DEBUG=0`。记录的墙钟时间含编译及等待 Cargo 锁的时间。严格审计使用原 `deny.toml`；锁图中注册表包 **421**，本轮新增 **0**。

## crates.io 与 Python 打包现状

- MSRV Cargo 对 **12/12** 个成员成功列出文件，逐包执行含解包编译的完整检查时 **1/12** 通过。其余 **11/12** 在解析尚未发布的内部依赖时退出 101。工作区原生 staging 和移除两条测试回边的隔离对照说明了首发顺序的障碍，归档验证仍须在二审使用完整包执行。[逐包审计、元数据与原始输出](package-audit.md)
- 对已发布的两份 wheel 直接读取 ZIP 与 METADATA。两份均含原生扩展的构建 SBOM，`Requires-Python` 为 `>=3.11`，许可为 Apache-2.0；`ontobase/py.typed` 和 `ontobase/_native.pyi` 均为 **0/2**，四组发布元数据（项目 URL、关键词、分类和作者）亦待补。[两份 wheel 的逐项结果](baseline.json)

## 保留资产与复跑入口

四件 v0.2 CLI/wheel 的大小、SHA-256 与审定 manifest 及 SHA256SUMS 相符，另五件文件的 SHA-256 与仓内发布记录逐一相符。Sprint 10 的 real、synthetic、synthetic-ci、corpus 与 Sprint 12 离线读者目录均在原位。基线中 `benches/run.py` 的内置默认位置为 `target/s10`，复用当前语料时显式传 **`--vector-inputs target/phase1/sprint10`**。`cold/run.py --tools` 的默认值已是 `target/s12-fixtures/table-reader`。[基准入口](../../../../../benches/run.py) · [冷湖读者入口](../../../phase1/sprint12/implementation/cold/run.py)

本轮的 Actions、双平台新 wheel、PEP 561、四个 Agent 示例与完整归档编译属于二审交付。设计提案和预定验收口径分别见 [ADR-021](../../../../adr/ADR-021-Release-Automation-and-SDK-Packaging.md) 与 [Phase 2 路线图](../../../../roadmap/PHASE2-IMPLEMENTATION-PLAN.md)。
