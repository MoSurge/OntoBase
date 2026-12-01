# ADR-015 · 快照检索与确定性行动沙箱

Sprint 7，第 14 周。查询和行动共用 ADR-014 的快照与授权边界。

## Wasmtime 依赖决策

行动运行时固定 Wasmtime 36.0.23，仅启用 `std`、`runtime` 与 `cranelift`。KBox 以同步 core Wasm 模块为部署单元。宿主不链接 WASI。安全、存储和目录契约继续通过 `ontobase-traits` 注入。

Wasmtime 与其 JIT 指令缓存辅助库在 Windows 使用 `windows-sys 0.60.2`，工作区 I/O 依赖使用 0.61 系列。`deny.toml` 仅豁免 0.60.2 的重复版本警告，待 Wasmtime 接受同一绑定系列后移除。漏洞、来源及许可证仍按原门禁逐包检查。首次引入的审计与 Windows x86_64 MSVC 构建分别见[严格审计](../validation/sprint7/week14/preflight-deny.txt)和 [Rust 1.90 构建](../validation/sprint7/week14/preflight-msrv.txt)。
