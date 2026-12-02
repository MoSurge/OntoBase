# Sprint 8 第 15 周验收

基线为 `bf262e9`（Sprint 7 PR #15）。依赖与可选 Python 成员在 `64b7421` 单独锁定。按 Cargo.lock 中 registry 包计数，从 398 项增至 414 项。10 组重复依赖及其版本集合均与基线相同，`deny.toml` 新增例外为零。最终工作区测试为 219 项通过、0 失败；9 项原有 Release 专项在常规运行中标记为 ignored。

| 契约 | 实测记录 |
| --- | --- |
| 双平台 Rust 1.90、无 Python 的默认依赖图及构建 | [Windows MSVC](preflight-windows.txt) · [Linux GNU 交叉构建及目标机启动](preflight-linux.txt) · [glibc 2.28 客体内原生冷构建](msrv-linux-native.txt) · [依赖审计](preflight-deny.txt) |
| 最终工作区门禁 | [fmt](fmt.txt) · [Clippy](clippy.txt) · [cargo-deny](deny.txt) · [workspace test](test.txt) · [MSRV](msrv-windows.txt) · [启用 Python 的额外 Clippy](clippy-python.txt) |
| 单二进制真实子进程 | [PGQ/GQL、stdio、HTTP 认证与诊断](cli-process.txt) |
| 图语言、授权历史、跨程序拒绝 | [原生 FreeJoin 与两种前端对拍](pgq-gql.txt) |
| MCP 四原语、双后端 × 双传输、取消与幂等 | [Release 专项](mcp-contract-release.txt) |
| CPython 3.11–3.15 常规 GIL 解释器 | [Windows Release wheel](windows-wheel-build.txt) · [Windows 安装与调用](windows-wheel-matrix.txt) · [manylinux wheel、ELF 审计及 glibc 2.28 五次安装](python-linux-release.txt) |
| 受影响引擎的既有 Release 回归 | [递归删改、权限与证明](core-regressions-release.txt) · [跨模态 MVCC、过滤 ANN](segment-regressions-release.txt) |

两端安装测试共用工作树中的 `crates/ontobase-python/tests/wheel_contract.py`。测试从源码树外导入已安装的扩展，创建临时库、触发 SHACL 违例、固定源提交运行两种图查询并检查证明。它还执行检索、PPR/PCST、What-If、污点审批、Wasm 回执重试和重启，验证同步等待期间其他 Python 线程可提交，以及取消等待后数据库仍可用。

推理 Release 日志末尾保留了段专项的第一次编译输出。旧构建目录解析不到当前 `ontobase-traits::QueryEvidence`；同一源码改用本周完整引擎的 Rust 1.90 MSVC 构建目录后通过。10 万次跨模态增删的 512,000 次状态核对为 0 偏差、0 幽灵；百万行 × 1024 维的四档 Recall@10 均为 160/160。

协议版本、图语法子集、嵌入式 operator 权限和取消边界见 [ADR-016](../../../adr/ADR-016-Protocol-and-Embedded-SDK.md)。本目录归档第 15 周的接口与安装验证；公开四维评测与 Quickstart 计时由第 16 周评审。
