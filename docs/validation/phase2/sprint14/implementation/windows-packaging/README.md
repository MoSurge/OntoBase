# Windows LICENSE 与归档验证

**正式的首次检出验证**在修复提交 `0f6d3e5` 的全新 Windows 默认检出中一次通过，耗时 562.459 秒，退出 0。独立 clone 使用 `core.autocrlf=true`，离线注册表只复制索引与压缩包，Cargo 编译目录启动时为空。11/11 个实际归档均在 Rust 1.90.0 上通过原生验证与解包后的全目标编译，每个归档还核对了源提交、SHA-256 和 LICENSE 内容。该次运行的 Cargo home、临时解包、编译输出与原始日志均位于新目录 `target/s14-implementation/clean-packaging/`。公开日志使用 `<fresh>` 表示该目录。[运行与退出码](fresh-checkout/run.txt) · [检出及执行环境](fresh-checkout/checkout.json) · [12 份 LICENSE 行尾](fresh-checkout/license-eol.txt) · [归档](fresh-checkout/archives.txt) · [解包编译](fresh-checkout/unpacked-tests.txt) · [结果](fresh-checkout/results.json) · [逐归档源码与哈希](fresh-checkout/archive-source.json) · [原始日志摘要](fresh-checkout/raw-digests.json)

## 修复提交前的工作树验证

Windows x64 MSVC，Rust 1.90.0，工作树基线 `ad4d572`，`core.autocrlf=true`。根 `.gitattributes` 对各层 `LICENSE` 指定 `text eol=lf`。主工作树与在空目录按 Windows 默认设置从索引新检出的 12 份 Apache-2.0 许可证均为相同的 LF 字节，SHA-256 为 `b2c51144173b705892d30f8051cb87ddadf8b70ecd574740349398ac83fa0e9f`。[逐文件字节与行尾核对](license-checkout.json)

原版 `release/package_check.py` 在主工作树运行 195.268 秒，退出 0。Rust 1.90.0 生成并原生验证了 11 个归档，脚本从实际 `.crate` 解包，对照源文件、许可证和注册表锁，并编译了解包工作区所有 targets。注册表包为 421 个，`ontobase-python` 保持 `publish = false`。实际归档的 SHA-256 已与记录逐份复核。[执行命令及退出码](run.txt) · [Cargo 归档验证](archives.txt) · [文件清单](file-lists.txt) · [解包编译](unpacked-tests.txt) · [11 份 SHA-256](results.json)

在本次既有工作树上转换 LICENSE 字节后、刷新索引前，Cargo 的脏文件检查将 `ontobase-id/LICENSE` 标为未提交。执行 `git add --renormalize -- LICENSE 'crates/*/LICENSE'` 后，12 份许可证的 Git blob 均与基线一致。正式验证使用原有 `core.autocrlf=true`，全程启用 Cargo 的脏文件检查。新检出会直接应用属性规则。[刷新前的诊断](pre-refresh/file-lists.txt) · [刷新前的退出码](pre-refresh/run.txt)

公开日志以 `<repo>`、`<temp>`、`<python>` 代替本机绝对路径前缀。原始字节保留在本机 `target/s14-implementation/windows-packaging/raw/`。

本次命令将既有 `target/s14-preflight/msrv/` 指定为可写 Cargo target，违反了本轮缓存只读约束。核对执行窗口内的修改时间，共有 `package/` 下 394 个文件和 `debug/` 下 512 个文件落在该窗口。该计数不能区分新建和覆盖。归档及解包验证的退出码见上方日志。后续运行应为 `--target-dir` 指定新目录。
