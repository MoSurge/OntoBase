# Sprint 11 依赖与 MSRV 预检

在 Sprint 10 审定提交 `20880e5d4589a85be108213626be6e381d913d6d` 的独立源码副本中，用空库目标验证拟议的工作区依赖边。该目标仅声明 `#![forbid(unsafe_code)]`。业务实现和端到端正确性留至第二评审点。首审工作树中没有修改产品 Cargo 清单、锁文件或审计策略。

| 检查 | Windows x64 MSVC 实测 |
| --- | --- |
| 依赖方向 | Cargo 成功解析 12 个成员。运行时新增直接依赖 `ontobase-memory`，后者的直接依赖为 `ontobase-id` 与 `ontobase-traits`。检查程序逐项比对前后的本地生产及构建边，变化仅上述三条。完整的本地边表按包名列出。[依赖图](dependency-graph.json) |
| 锁文件与 features | 新锁仅新增本地 memory 包，并在 runtime 依赖表增加该包。414 个注册表包的完整锁记录逐项相同。对 MSVC 平台运行 Cargo metadata，在默认工作区配置下解析的 373 个注册表节点及其启用的 features 与基线逐项一致。新增审计例外 0。[输入与工作区摘要](dependency-graph.json) |
| 严格审计 | `cargo deny check --deny warnings` 使用现有全 feature 审计配置，advisories、bans、licenses 和 sources 全部通过，退出码 0。[原始输出](deny-windows.txt) · [工具版本与 RustSec 修订](environment-windows.txt) |
| MSRV 构建 | `cargo +1.90.0 build --locked --workspace` 编译全部 12 个本地成员并退出 0，用时 37.90 s。运行时、memory 探针及全部原有引擎成员均出现在构建输出中。复用已编译的第三方依赖缓存，默认 workspace features。[构建输出](msrv-windows.txt) |

### 从仓库根目录复跑

需要 Python 3.11+、Git、Rust 1.90.0 与 cargo-deny。首次在新机器运行时可先用 `cargo +1.90.0 fetch --locked` 填充缓存。脚本从命名 Git 树取出源文件，在一个新目录中创建清单探针，先用原锁离线解析，再验证拟议依赖的锁与 feature 差异。已存在的探针目录会被拒绝，后续复跑可改用新的目录名。[预检脚本](dependency_probe.py)

```shell
python docs/validation/phase1/sprint11/preflight/dependency_probe.py target/sprint11-dependency-probe
cd target/sprint11-dependency-probe
cargo deny check --deny warnings
cargo +1.90.0 build --locked --workspace
```
