# Sprint 9 · 第一次评审实测

源码来自 `git archive fc7beddb6f89daa65bdc354af48447ee9f41053c`，在 Windows x64 MSVC 的独立目录构建。11 个工作区成员共用原始锁文件，含 414 个 registry 包，`pin-project-lite` 为 0.2.19。`Cargo.lock` 与 `deny.toml` 的 Git blob 分别为 `8566950a1e5804e72a7d0d85b7dfd8caf7731103` 和 `8ed1a3035720c88b4f87b06ca5bc551289a2c6ba`。此次提案新增产品依赖、锁定版本和审计例外均为零。

| 检查对象 | 实际执行与结果 |
| --- | --- |
| 依赖图和许可证 | cargo-deny 0.22.2，`cargo deny check --deny warnings`。advisories、bans、licenses、sources 均为 ok。[原始日志](deny-windows.txt) |
| MSRV 和 Python 隔离 | Python、python3 和 py 均不在 PATH，`PYO3_PYTHON` 指向不存在的文件。默认构建/测试依赖树无 PyO3。Rust 1.90.0 全工作区构建成功，工作区测试 **219 通过、0 失败、10 项按定义忽略**。其中含原有插件组装、双后端协议和污点门禁用例。[原始日志](no-python-msrv-windows.txt) |
| 格式与静态检查 | stable Rust 的全工作区格式检查及所有目标 Clippy，警告按错误处理。[fmt](fmt-windows.txt) · [Clippy](clippy-windows.txt) |
| LLGuidance 官方消费端 | 在单独的 CPython 3.13.2 环境测试 MIT 许可的 1.9.1 wheel。14 个 token 掩码/EOS 用例通过，并观察到 2 个预期的 schema 编译拒绝。此次仅验证官方消费端与既有夹具；Rust 导出器与真实抽取写入在第二次评审验收。[探针、固定版本与运行方法](llguidance.md) · [逐例输出](llguidance-windows.txt) |

## 复跑 Rust 基线

在已安装 Rust 1.90.0、稳定版的 rustfmt/Clippy、cargo-deny 与 MSVC 的 Windows 主机上，从仓库根目录打开一个新的 PowerShell 会话。以下命令创建临时副本，不依赖开发机绝对路径。首次运行 Cargo 和审计需要访问其注册表及公告库。

```powershell
$probe = Join-Path ([IO.Path]::GetTempPath()) ("ontobase-s9-" + [guid]::NewGuid())
$src = New-Item -Type Directory -Path (Join-Path $probe 'source') -Force
git archive --format=tar -o (Join-Path $probe 'source.tar') fc7beddb6f89daa65bdc354af48447ee9f41053c
tar -xf (Join-Path $probe 'source.tar') -C $src.FullName
$cargoBin = Split-Path (Get-Command cargo.exe).Source
$gitBin = Split-Path (Get-Command git.exe).Source
$env:PATH = @($cargoBin, $gitBin, "$env:SystemRoot/System32", "$env:SystemRoot/System32/WindowsPowerShell/v1.0") -join ';'
$env:PYO3_NO_PYTHON = '1'
$env:PYO3_PYTHON = Join-Path $probe 'no-interpreter-present.exe'
if (Get-Command python,python3,py -ErrorAction SilentlyContinue) { throw 'Python on probe PATH' }
$env:CARGO_TARGET_DIR = Join-Path $probe 'build'
$env:CARGO_PROFILE_DEV_DEBUG = '0'
$env:CARGO_PROFILE_TEST_DEBUG = '0'
$env:CARGO_INCREMENTAL = '0'
$env:CARGO_BUILD_JOBS = '8'
Set-Location $src.FullName
$tree = cargo +1.90.0 tree --locked --workspace --target x86_64-pc-windows-msvc -e normal,build,dev --prefix none
if ($LASTEXITCODE -ne 0 -or ($tree -match '^pyo3(?:-| )')) { throw 'Unexpected default dependency graph' }
cargo +1.90.0 deny check --deny warnings
cargo +1.90.0 build --locked --workspace
cargo +1.90.0 test --locked --workspace
cargo +stable fmt --all -- --check
cargo +stable clippy --locked --workspace --all-targets -- -D warnings
```

此次操作验证的是 Windows 上合并基线的默认构建和测试。v0.1 的 glibc 2.28 与双平台 Python 实测另见[已有发布验收](../../../sprint8/week16/README.md)。Sprint 9 新接口、1,000 条 CHK-08 以及后续 Sprint 新依赖的双平台结果在各自评审点重新测量。
