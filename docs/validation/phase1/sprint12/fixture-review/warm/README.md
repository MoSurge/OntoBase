# 温层复验 · 单段无压缩 Vortex v1

**此子集已通过官方读者互读及两平台隔离门禁。** Rust 文件探针用 Google FlatBuffers 写入 VTXF v1 的文件头、数据段、数组树、DType、Layout、Footer 和 Postscript。标准编码 ID 为 `vortex.flat`、`vortex.struct`、`vortex.primitive`。独立进程通过 crates.io 上的官方 `vortex 0.69.0` 执行 `open_path → scan → read_all`，再用其标量 API 核对每一个值、列名、类型、浮点负零与整数边界。[Vortex 文件格式](https://docs.vortex.dev/concepts/file-format) · [上游线格式定义](https://github.com/vortex-data/vortex/tree/8b09d0c6f14a579ae60f38abb45defebbb1bc5c4/vortex-flatbuffers/flatbuffers) · [独立读者源码](reference-reader/src/main.rs)

| 源文件 | 行 × 列 | 官方读者正对照 | 两平台产物 |
| --- | --- | --- | --- |
| [telemetry.vortex](fixtures/telemetry.vortex) | 5 × 4 | 20 个实值，涵盖 `u64::MAX` 流 ID、序号、`i64::MIN/MAX` 事件时间、`-0.0` 与正负采样值 | 992 B，逐字节相等 |
| [objects.vortex](fixtures/objects.vortex) | 4 × 17 | 68 个实值，涵盖高位实体 ID、16 个有类型属性、负数与零值 | 2,408 B，逐字节相等 |

### 实测证据

- 使用本地合并基线 `abd3da2` 的完整 workspace 和精确产品锁，只在隔离副本追加 probe 成员。已有 414 个注册表包的 `(name,version,checksum)` 集合逐项相同。探针直接依赖 Arrow array/buffer 58.4.2、FlatBuffers 25.12.19 和已有 BLAKE3 1.8.8 的 `pure` feature。Windows x64 MSVC Rust 1.90.0 新目标构建将 `CC`、`CXX` 与 `LIBCLANG_PATH` 指向不可用工具，退出 0。语料读回退出 0。严格 cargo-deny 0.22.2 对未改的策略与 RustSec `7720381ba9643c278c87f0a39c94c5e129d1522d` 的四类检查全部通过。[包与文件摘要](pins-and-digests.json) · [构建](windows-build.txt) · [禁用原生编译器的独立构建](windows-no-native-tools.txt) · [目标依赖树](windows-tree.txt) · [严格审计](windows-deny.txt)
- glibc 2.28 x86_64 Linux 使用相同源码及 probe 锁、Rust 1.90.0，生成两份文件并逐列无损重开，执行同策略严格审计。Windows 上的独立官方读者分别消费 Windows 和 Linux 生成的文件，两次均退出 0。官方读者依赖在其专属 workspace/锁中，作为验证工具运行。该读者的 250 个注册表包不属于温层 codec 的候选依赖。[Linux 原生构建、读写、ELF 与审计](../platform/warm-linux.txt) · [Windows 文件的官方读取](reference-windows-files.txt) · [Linux 文件的官方读取](reference-linux-files.txt) · [独立读者锁](reference-reader/Cargo.lock)
- 在每个输入上，原生解码检查外部给定的内容摘要、文件尾、各元数据段范围、字段类型、布局、数组编码、缓冲区长度与对齐。文件读取到一份对齐缓冲。Arrow 数组切片与该缓冲共享相同地址，释放文件缓冲句柄后每一字段/行仍与源数值逐位相同。合法文件放入偏移 1B 的 Arrow 缓冲时，解码明确返回错误。对非法头 magic、非法 Postscript 长度、截断输入三种结构损坏重新计算输入摘要后仍须拒绝，第四种原始值 bit flip 依据固定摘要拒绝。每个文件四例、合计八例，另有两例未对齐输入。内容摘要来自外部清单契约，VTXF 文件字节完全沿用标准格式。[探针与差错用例](src/main.rs) · [安全解码](src/read.rs) · [逐文件运行日志](windows-io.txt)

### 兼容边界与复跑

本次读写支持单个无压缩、非空结构体 schema，最多 64 个非空 `u64/i64/f64` 列、16,384 行和 16 MiB，固定小端平台。Arrow 检查覆盖值缓冲从读入后的共享与生命周期。压缩、可空/嵌套/变长列、跨块索引和授权发布均留在后续实施门禁。产品若需要完整 Vortex SDK 的任意布局读取，还须单独解决原生/许可证依赖。上轮锁定的 `vortex-file 0.69.0 → vortex-io → custom-labels 0.4.6` 在 Unix 引入 C++ 和 bindgen；`vortex-array` 引入原策略未放行的 enum-iterator 链。本轮成功路线为独立实现标准子集。[上轮原生依赖证据](../../preflight/linux/native-paths.txt) · [上轮严格审计](../../preflight/windows/combined-deny.txt)

从仓库根运行以下 PowerShell。独立读者只链接固定版本的官方 Vortex 与 Tokio；两者持有单独的 workspace。传入 Linux 导出的文件目录，可复跑 Linux 字节的独立跨读。

```powershell
$review = "docs/validation/phase1/sprint12/fixture-review"
python "$review/materialize.py" warm target/s12-fixture-repeat/warm
Push-Location target/s12-fixture-repeat/warm
cargo +1.90.0 build --locked -p s12-vortex-probe
cargo deny check --deny warnings
cargo +1.90.0 run --locked -p s12-vortex-probe -- ../warm-output
Pop-Location
cargo +1.90.0 run --locked --manifest-path "$review/warm/reference-reader/Cargo.toml" -- target/s12-fixture-repeat/warm-output
```
