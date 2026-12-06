# Sprint 14 基线门禁与 `.crate` 核验

测试提交 `8dc0cbf567568b59427e2073b794df9aa98e91a2`，平台 Windows x64 MSVC，稳定版 Rust 1.100.1、最低 Rust 1.90.0、cargo-deny 0.22.2。产品锁有 421 个注册表包。目标目录位于 `target/s14-preflight/`；日志中的 `<repo>`、`<temp>`、`<cargo>` 等表示本机路径前缀。[环境、产品文件 Git blob 与审计数据库提交](environment.json) · [逐项结果](results.json)

| 检查 | 退出码 | 用时 |
| --- | ---: | ---: |
| [fmt](fmt.txt) | 0 | 11.211 s |
| [Clippy 全 workspace、全 targets，告警视为错误](clippy.txt) | 0 | 165.117 s |
| [严格 cargo-deny](deny.txt) | 0 | 31.014 s |
| [无 Python 默认 workspace 测试](test-no-python.txt) | 0 | 380.722 s |
| [Rust 1.90.0 全 workspace 编译](msrv.txt) | 0 | 234.441 s |
| [11 个 `.crate` 及解包后全部 targets 编译](packages.txt) | 0 | 188.179 s |

默认测试得到 310 passed、0 failed、17 ignored。Cargo 子进程设置 `PYO3_NO_PYTHON=1`，移除 Python 环境配置并逐个检查 `python.exe`、`python3.exe`、`py.exe` 均不在其 PATH。`cargo-deny` 返回 `advisories ok, bans ok, licenses ok, sources ok`。

## 精确字节验证与行尾

本机原工作树启用了 Git `core.autocrlf=true`，根 `LICENSE` 为 LF，11 份 crate `LICENSE` 为 CRLF。第一次 `cargo package` 完成 11 包归档和原生验证，随后 `release/package_check.py` 在第一个包按字节比较 Apache-2.0 许可证时退出 1。Git 提交中根文件与 11 份副本均为同一 LF 内容。12 个文件的工作区 SHA-256、CRLF 数及 Git blob 已逐项记录。[首次核对输出](packages-attempt1.txt) · [首次 Cargo 归档日志](archives-attempt1.txt) · [行尾实测和独立检出命令](license-checkouts.json)

在同一提交的独立本地 clone 指定 `core.autocrlf=false`，检出该完整提交并验证状态干净后，使用原版 `release/package_check.py --offline` 复跑。注册表缓存已预热。11/11 实际归档均通过内容和许可证核验；从这些归档解出的临时 workspace 再以 Rust 1.90.0 执行 `cargo test --no-run --locked --offline --workspace --all-targets`，退出 0。逐个核对 `.cargo_vcs_info.json` 的源提交，并独立哈希比对 11 个 `.crate`。`ontobase-python` 是唯一 `publish=[]` 的成员。[Cargo 归档与验证](archive-verification/archives.txt) · [打包文件列表](archive-verification/file-lists.txt) · [解包全目标编译](archive-verification/unpacked-tests.txt) · [归档尺寸与 SHA-256](archive-verification/results.json) · [归档源提交核对](archive-verification/source-commits.json)
