# Phase 2 · v0.3.0 公开实施计划

Phase 2 的首项交付是让外部开发者能安装带类型提示的 Python SDK，并在五分钟内用真实 OntoBase 引擎接通一个 Agent 工具循环。Sprint 13 的设计基线为 `origin/develop` 的 `8df9d59`，对应已发布的 v0.2.0 功能。v0.3.0 是本阶段的目标版本，本文中的门槛供评审使用。既有发行物、平台范围和历史结果可从 [v0.2.0 发布清单](../../release/v0.2/manifest.json)和 [v0.2.0 签发记录](../validation/phase1/v0.2-rc/README.md)核对。

| Sprint | 交付边界 | 评审决定 |
| --- | --- | --- |
| 13 · 第 25–26 周，已合入 | 发布自动化、Cargo/PyPI 打包就绪、PEP 561、四组双语 Agent 示例 | 托管演练 8 项验证成功，3 项发布跳过。PR #31 合入 `develop` 后形成 Sprint 14 基线 `8dc0cbf`。 |
| 14 · 第 27–28 周，待本地二审 | W3C RDF 三格式、只读 SPARQL 核心子集、v0.2.0 消费者升级回归，贯通 CLI、Python 与受限 MCP | 首审通过 `ad4d572`。产品源码 `2b9e748`，包含默认全局治理和显式授权域视图。[ADR-022](../adr/ADR-022-W3C-RDF-SPARQL-and-Upgrade-Compatibility.md) · [二审矩阵与双平台日志](../validation/phase2/sprint14/product/README.md) |
| 15 · 第 29–30 周，计划 | 六插件 Trait 稳定性冻结审计、本地 GGUF 等 Token QA 生成端 EM/F1、v0.3.0 正式发版 | 先评审兼容性和可复现的候选证据，再独立批准候选 SHA、标签与发布渠道。 |

## Sprint 13 · 两个本地评审点

1. **第一次评审。** 从 `8df9d59` 建 `feat/sprint13-release-automation-examples`，提交本路线图、ADR-021 及预检证据。按成员清点 12 个 Cargo 包的发布元数据、路径依赖、文件列表与实际打包结果；将基线退出码和缺口归档，并运行下列五项门禁。停在本地 DCO 提交，待审定选项后开始实现。[ADR-021 决议](../adr/ADR-021-Release-Automation-and-SDK-Packaging.md) · [预检证据](../validation/phase2/sprint13/preflight/)
2. **第二次评审。** 在相同产品依赖基线上完成下表交付。归档实际命令、工具版本、提交 SHA、逐项分母、断言和退出码。合计 421 个产品注册表包，新增 0，`deny.toml` 差异为零。双语首页和发布指南在示例可以运行后链接到双语示例索引，逐项标出真实服务与确定性离线运行方法。提交本地 DCO 后停审。[工作区工程规约](../../AGENTS.md) · [现有发布规约](../../release/README.md)

| 交付 | 可复跑的验收 |
| --- | --- |
| 双平台构建与清单 | 在 Windows x64 MSVC 与官方 manylinux_2_28 x86_64 容器使用 Rust 1.90.0、maturin 1.16.0 构建两份 CLI、两份 `cp310-abi3` wheel。检查 Linux wheel 的 manylinux 策略、CLI 与 wheel 内 ELF 的最高 GLIBC 符号 ≤2.28。两平台分别在源码树外安装同一份该平台 wheel，以常规 CPython 3.11–3.15 验收 10/10 格，并运行空缓存 300 秒 Quickstart。归档制品散列、许可声明、CycloneDX SBOM 和日志。 |
| 发布工作流 | 所有外部 Action 固定完整提交 SHA。手动运行默认 `dry_run=true`，仅上传 Workflow Artifact。正式标签下，在全部门禁通过后核验九件资产，再由分立的最小权限作业发布 GitHub Release 和经 Environment 保护的 PyPI OIDC 包。核对版本、重试、已存在制品的摘要及两处发布状态。 |
| SDK 与 crates.io | 在已安装的 wheel 上对照 `ontobase._native` 与 `_native.pyi` 的导出和参数，运行静态类型检查，检查最终两份 wheel 中的 `py.typed`、类型桩、包元数据、README 渲染与 RECORD。按工作区拓扑检查所有可发布 crate 的文件列表、归档和解包验证，记录每包结果；给 `ontobase-python` 补上 `publish = false` 并检查该约束。本阶段 crates.io 验收止于本地打包。 |
| 四组 Agent 示例 | 每例用实际编译的 CLI 或已安装的 wheel 跑通 `--offline`，确定性输入、零 API Key，记录 4/4 分项结果。真实模式提供有版本说明的客户端、模型端点或框架连接方法；分别标注实测路径和需要外部服务的路径。可选模型、框架、类型检查器仅在独立示例或工具环境中安装。 |

工作区五项基线命令如下。默认测试覆盖无需安装 Python 的 Rust 工作区，嵌入式 Python 的验证另在 wheel 矩阵进行。

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo deny check --deny warnings
cargo test --workspace
cargo +1.90.0 build --workspace
```

首次托管演练经默认分支只读入口触发。首轮暴露 Linux 宿主读 wheel 的权限问题，修复提交 `3aebe64` 在审计后设置最终文件权限。重演核对了全部四个已测平台制品的 SHA-256，随后功能分支合入 `develop`。[入口 PR #30](https://github.com/MoSurge/OntoBase/pull/30) · [成功演练](https://github.com/MoSurge/OntoBase/actions/runs/47620344119) · [功能 PR #31](https://github.com/MoSurge/OntoBase/pull/31)

## 第 26 周 · 示例的观察点

| 示例 | 开发者运行后能验证什么 |
| --- | --- |
| `mcp-client-configs/` | Claude Desktop 与 Cursor 模板说明各自适用的接入方式。烟测用 stdio 和带 Bearer 的回环 Streamable HTTP 对照发现并调用四工具，核对 grammar 资源和按作用域公开的记忆/归档能力。grounding 步骤调用现有 wire 名 `onto_ground_entities`，其余为 `onto_expand_context`、`onto_simulate_hypothesis`、`onto_invoke_action`。 |
| `constrained-extraction-agent/` | 发布 TBox/SHACL 后导出 LLGuidance 文法。离线候选与真实端点候选复用同一宿主门禁。重开库核对非法事实为零，合法事实保留来源和 `ExternalUntrusted`。检查身份键与获权证据、待审结果、可信宿主恢复和同键重放。 |
| `bitemporal-memory-telemetry/` | 对照三个记忆层在固定时刻的获权排名、含 `@immortal` 的衰减行为及迟滞阈值两侧的预期状态区间。通过有效时刻快照做历史点查，导出 Iceberg v3 和段包，在空目录恢复后对拍同一历史查询。 |
| `agent-loop-adapter/` | 用 `AsyncOntoBase` 驱动两次工具调用，检索到的外部证据随决策上下文传给行动。检查需审批时 guest 调用和持久写入均为零，取消时按持久发布点核对回执；以并行 Python 线程确认同步调用释放 GIL。对接真实框架时沿用同一宿主权限与取消路径。 |

## Sprint 14 · 标准交换与真实旧消费者

- **第 27 周。** 在共用 RDF 项模型上实现 N-Triples、Turtle 和 JSON-LD 1.1 的可移植子集。通过宿主执行整批幂等写、SHACL、受管槽与外部来源信任门禁。固定快照导出可见事实、时间和来源，以独立标准读者验证三种格式。[ADR-022 决议](../adr/ADR-022-W3C-RDF-SPARQL-and-Upgrade-Compatibility.md) · [首审基线、文法与探针](../validation/phase2/sprint14/preflight/README.md)
- **第 28 周。** 将 SELECT、ASK、受限 CONSTRUCT、左连接与有界路径绑定至既有授权会话。对照 PGQ、GQL 和原生执行结果，复跑真实旧库、旧六插件、空实例恢复与撤回；CLI、安装 wheel 和 MCP 使用同一权限/取消契约。首审后以本地实现及完整实测作第二次评审。[Sprint 14 验收矩阵](../validation/phase2/sprint14/acceptance-contract.md)

## Sprint 15 · 冻结 API、生成端评测与正式签发

- 对 `ontobase-traits` 六插件冻结对象安全、缺省拒绝、序列化边界和消费者源码兼容，运行旧实现的重编译、替换后端及新旧能力协商矩阵。签发前复验 Sprint 14 承诺的 RDF 项、历史时态与授权边界。
- 用固定的本地 GGUF 权重、tokenizer、采样设置和公开样本运行三路等 Token Grounded QA，记录权重摘要、证据 P/R、EM/F1、可支持覆盖率、弃答/幻觉分母、隐藏诱饵泄漏和原始输出。模型缺失时保留可重跑命令与未测状态；生成端结论须以实跑另行验收。[既有基准入口](../../benches/README.md)
- 在获批候选 SHA 上复跑统一基准、CLI 与 wheel 双平台十格 CPython、双平台各三次空缓存 ≤300 秒 Quickstart 和托管 dry-run。归档双语迁移/恢复说明、CHANGELOG、SBOM、第三方声明、九件资产和 SHA-256。正式标签、GitHub Release 与 registry 渠道另按 ADR-021 获准签发。[签发规约](../adr/ADR-021-Release-Automation-and-SDK-Packaging.md) · [Quickstart](../../quickstart/README.zh-CN.md)

三个 Sprint 沿用 Apache-2.0、Edition 2024、resolver 3 与 Rust 1.90.0。示例经现有 CLI、MCP 和公开 SDK 接入，宿主通过六插件和 `OntoBaseBuilder` 组装引擎。v0.2.0 的存储格式、公开 API 与安全边界继续作为兼容基准。范围变更、新产品依赖及远期架构选项须另行评审。[Phase 1 实施记录](PHASE1-IMPLEMENTATION-PLAN.md) · [远期选项准入条件](LONG-TERM-OPTIONAL-ROADMAP.md)
