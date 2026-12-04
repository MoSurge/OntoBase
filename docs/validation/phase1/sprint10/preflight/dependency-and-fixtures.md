# Sprint 10 依赖与历史段预检

在已通过评审的 Sprint 9 提交 `f10a574b5f96d4248ca1f55f372038b2c47b3181` 上创建独立工作树，用 Windows x64 MSVC、Rust/Cargo 1.90.0 和 cargo-deny 0.22.2 运行以下检查。本文记录提案基线。第 20 周需用实现后的读取器再跑同一对夹具，并验证新写入的各类段。[环境、摘要和 RustSec 数据库提交号](inputs-windows.txt)

| 检查 | 实测结果 |
| --- | --- |
| 依赖集合与合规配置 | 提案使用现有 Rust crate 和标准库。全部 Cargo 清单、锁文件和 `deny.toml` 与基线的 Git 差异为空。锁文件含 414 个注册表包、11 个工作区包，新增重复版本或许可例外 0 个。Python 3.11+ 标准库可独立复核输入摘要。[输入检查脚本](verify_inputs.py) |
| 严格审计 | `advisories ok, bans ok, licenses ok, sources ok`，退出码 0。使用项目的全 feature 依赖审计配置。[审计输出](deny-windows.txt) |
| MSRV 构建 | Rust 1.90.0 在 x86_64-pc-windows-msvc 上用锁定依赖成功构建全部工作区成员的默认 feature，退出码 0。本次复用既有依赖编译缓存。[构建输出](msrv-windows.txt) |
| 旧纯图段 | 1,509 B，能力位 `0x03`。全段内容寻址校验与原读取器打开均通过。用固定断言验证租户、存活位、双向 CSR 顺序、污点和策略标签，专项 1 passed。[测试输出](fixtures-graph-windows.txt) · [旧字节出处](../../../../../crates/ontobase-segment/tests/fixtures/sprint3-3546e78-graph.md) |
| 旧多模型向量段 | `c993a8a-multifield.oseg` 为 2,912 B，能力位 `0x07`。用固定内容地址验证全段，打开 OSEG 和向量索引并校验索引。相同谓词的 1-bit 与 4-bit 模型均读出预期导航邻居、序号与有效时间，并在固定过滤掩码下返回预期的两个命中及距离，专项 1 passed。[测试输出](fixtures-vector-windows.txt) · [原断言](../../../../../crates/ontobase-segment/src/vector/compatibility.rs) |

## 从仓库根目录复跑

安装 Rust 1.90.0、cargo-deny 0.22.2 及 Python 3.11+ 后运行。依赖版本与夹具的校验使用 Git 中的 LF 文本、原始二进制及 SHA-256。OSEG 的运行时内容地址由库内测试按 `BLAKE3(节点数 BE u32 || 全部段字节)` 独立验证。

```shell
python docs/validation/phase1/sprint10/preflight/verify_inputs.py
cargo deny check --deny warnings
cargo +1.90.0 build --locked --workspace
cargo +1.90.0 test --locked -p ontobase-segment --lib tests::sprint3_graph_fixture_keeps_identity_liveness_both_directions_and_taint -- --exact
cargo +1.90.0 test --locked -p ontobase-segment --lib vector::compatibility::open_and_query_original_fixed_degree_multifield_segment -- --exact
```

本次本地构建设置为 `CARGO_PROFILE_DEV_DEBUG=0`、`CARGO_PROFILE_TEST_DEBUG=0`、`CARGO_INCREMENTAL=0`、`CARGO_BUILD_JOBS=8`。两条测试命令应各执行一个测试，可直接在日志中核对计数。
