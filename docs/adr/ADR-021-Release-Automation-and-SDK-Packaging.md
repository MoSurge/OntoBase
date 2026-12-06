# ADR-021 · 发布自动化、SDK 打包与 Agent 示例

**状态：提案，Sprint 13 第一次评审。** 基线为 `origin/develop` 的 `8df9d59`。本决策沿用 v0.2 的两种平台、九件发布资产和六插件边界。Sprint 13 只涉及交付工具、包元数据、类型信息和示例。产品锁保持 421 个注册表包、Edition 2024、resolver 3、Rust 1.90.0 和原许可证策略。五项门禁与打包基线见[预检记录](../validation/phase2/sprint13/preflight/README.md)。

## 发布入口与权限

| 入口 / 作业 | 允许的效果 | 放行条件 |
| --- | --- | --- |
| `workflow_dispatch` | 在选定 ref 构建、验证并上传限期保留的 Workflow Artifact 与日志 | 布尔输入 `dry_run` 默认 true。显式传 false 时在预检拒绝。任何 dispatch 均无发布作业、OIDC、仓库写权限或 registry 凭据 |
| `push.tags: ['v*.*.*']` | 构建并运行与手动模式相同的门禁 | glob 后再做严格版本校验。建议本期仅接受稳定 `vMAJOR.MINOR.PATCH`，去掉 v 后必须等于 Cargo 工作区版本、PyPI 版本和 CHANGELOG 节。剥离附注标签，校验 commit 已进入受保护 main，检出该 commit 并绑定整条流水线 |
| GitHub Release | 按标签创建草稿，校验全部资产后转正 | 依赖全部构建、测试与清单作业成功。独立作业仅获 `contents: write`，无需 OIDC |
| PyPI 或 TestPyPI | 上传已验的两件全引擎 wheel | 独立 Linux 发布作业仅获 `id-token: write`（下载所需读权限按需限定）。仓库级受控选项在两个预定义 Environment 与索引组合中选择，拒绝任意 URL。Environment 限制发布标签并要求维护者审批。按仓库、`release.yml` 及环境分别登记 Trusted Publisher |

顶层 `permissions: {contents: read}`，其余权限默认关闭。构建与验证无发布授权，checkout 不保留凭据。所有外部 `uses:`（含可复用作业）固定到已核验属于官方仓库的完整 40 位 commit，旁注版本。沿用当前 CI 的 checkout 与安装器 pin，对新增的 Python 安装、artifact 传输与 PyPI 发布 action 同样执行静态检查。容器以官方镜像的 sha256 digest 固定，构建工具锁版本，归档 Rust、镜像、解释器、工具与 action 版本。PR 只能验证，外部输入不能选择发布目标、命令或待上传文件。仓库和 Environment 的标签规则承担发布者授权。PyPI 不保存长期 Token。[GitHub Actions 安全指南](https://docs.github.com/en/actions/reference/security/secure-use) · [PyPI Trusted Publishing](https://docs.pypi.org/trusted-publishers/using-a-publisher/)

同版本运行串行化。组装作业只消费同一次运行、同一 commit 的不可变 artifact ID，验证来源、允许的文件名/数量、字节数与 SHA-256。正式作业只读制品，避免在写权限/OIDC 环境构建或运行包内代码。Release notes 取对应 CHANGELOG 节。重试先比对 tag、commit、文件名和摘要，仅续传缺件，任何同名异字节或标签漂移都停止。PyPI 独立核验既有 filename 与 SHA-256 后再补齐。两个服务的状态分别记录，一方失败只补做该方，保留第一次验证过的字节。重构建得到不同字节须重新评审。

**首次手动触发有一个部署前提。** GitHub 要求默认分支已登记同路径的 `workflow_dispatch` 文件，之后才能指定特性分支 ref。本仓默认分支为 main，目前仅有 `ci.yml`。建议二审通过后经单独批准的最小 PR 在默认分支登记只读、无发布能力的手动入口，然后在本仓特性分支上运行完整 dry-run，再发实现 PR。若要求默认分支在此前零变动，可在维护者控制的隔离仓库先登记并实跑，再于主仓入口可用时补跑并分别标记来源。本地检出和语法检查不足以证明分支 dispatch 已通过。[GitHub 手动触发前提](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow)

## 同一批字节的构建与验证

版本取自本轮经核验的源码和制品。当前 `inventory.py` 固定写入 `release-candidate`，实现时增加显式状态，演练保持 `release-candidate`，正式标签发布写入 `released`。将同一清单的预期版本传入所有安装及场景夹具，核对 CLI、wheel 的 metadata 和运行输出。每次使用本轮输出目录，避免自动读取历史 `dist/v0.2/` 或 `release/v0.2/` 使矩阵误绿。

1. 在干净检出上核验依赖、DCO、workspace 五门禁及 Rust 1.90.0。Windows x64 MSVC 与官方 `quay.io/pypa/manylinux_2_28_x86_64` 两端各用 Rust 1.90.0、`cargo build --release --locked`、`maturin==1.16.0` 构建一件 CLI 和一件完整引擎 wheel。Python 绑定只在打 wheel 时启用，默认 workspace 测试不依赖 Python。核验 PE/ELF 架构、WHEEL 内外标签和原生模块。目标标签分别为 `cp310-abi3-win_amd64` 与 `cp310-abi3-manylinux_2_28_x86_64`。[现有构建规约](../../release/README.md) · [PyPA manylinux 镜像](https://github.com/pypa/manylinux)
2. Linux 构建要求 `--compatibility manylinux_2_28 --auditwheel check`，将策略不符作为 maturin 失败。独立 PyPA 工具再对完成重打包的 wheel 运行 `auditwheel show` 核对可用策略和外部共享库。单独的 PyPA CLI 所提供的审计命令为 `show`；上文 `check` 是 maturin 的模式。保留原始输出。对 CLI 和 wheel 解包后的**每个 ELF**运行 `readelf -WV`，逐个检查 Version needs 的 GLIBC 符号，按整数元组比较并断言最高版本 ≤ (2, 28)，拒绝 GLIBC_PRIVATE、无法识别的 ABI 需求和意外外部库。记录 NEEDED 与解释器，实际在 glibc 2.28 上执行两件产物。[Maturin 兼容性审计](https://www.maturin.rs/distribution.html) · [PyPA auditwheel](https://github.com/pypa/auditwheel)
3. 从同一产品锁与工具链运行 `release/notices.py`、`release/sbom.py` 并核对审定基线的 `deny.toml`、421 个源包及许可证。用 `release/wheel_notices.py` 核验原 RECORD、嵌入项目/第三方/Rust 声明、保留并验证 wheel 自带构建 SBOM，重算最终 RECORD。锁图 SBOM 与 wheel 构建 SBOM 各自验证覆盖范围。最后以 `release/inventory.py` 从成品生成 manifest 与 SHA256SUMS。正式状态只用于正式发布，`engine_revision` 使用实际构建 commit。九件为两 CLI、两 wheel、`manifest.json`、`SHA256SUMS`、`THIRD-PARTY-NOTICES.txt`、`RUST-STDLIB-NOTICES.html`、`sbom.cdx.json`；SHA256SUMS 沿用四件原生产物的口径，工作流另核验全部九件的传输摘要。许可证核对 JSON 归入验证 artifact。[v0.2 清单](../../release/v0.2/manifest.json) · [许可证核对](../../release/v0.2/license-check.json)
4. 每平台把同一最终 wheel 装入源码树外的 5 个独立空 venv，覆盖标准有 GIL 的 CPython 3.11、3.12、3.13、3.14、3.15，共 10 格。清除 PYTHONPATH、禁用用户 site 与 pip 缓存，以 `--no-index --no-deps` 安装该文件。逐格核验准确 minor、架构、安装路径、CLI/wheel 版本、同步 GIL 释放、异步取消在提交前后对应零写入／原回执，以及 Phase 1 功能。CPython 3.10 仅提供 ABI 下界。版本预期从经核验的候选清单取得；旧 `wheel_matrix.py` 写死 0.2.0 的断言与 Quickstart 的默认路径须在实现时参数化并保留 v0.2 复跑方式。[现有矩阵及六次计时](../validation/phase1/v0.2-rc/README.md)
5. 每平台执行三次 `quickstart/verify.py --artifacts … --manifest …`，每次使用独立 HOME/临时目录、空缓存、空库与最终制品。计时从访问本轮制品镜像起覆盖 SHA 校验、安装、真实 MCP、湖导出及段包恢复，每次 ≤300 秒。保存逐项耗时、分母、输入摘要和退出码，并区分制品镜像计时与公网下载计时。两端构建、10 格矩阵、六次 Quickstart、示例与打包门禁全绿后，可交接同一批制品给发布作业。

## Python 与 Rust 注册表就绪

Python 包保留 `requires-python = ">=3.11"`、SPDX `Apache-2.0`、现有包名/模块名和 abi3。补维护团队 authors（由维护者核对署名）、项目/文档/问题/源码 URL、可检索关键词、准确的 3.11–3.15 与 Rust 分类以及使用说明。对最终 wheel 的 METADATA、Content-Type 与正文执行 `twine check --strict` 并检查 PyPI README 的链接/图片可远程解析。2026-12-06 只读查询 PyPI 和 TestPyPI 的 `/pypi/ontobase/json` 均返回 HTTP 404。首发需维护者核实名称资格、账户与项目管理权限，分别绑定待创建项目的 Publisher；pending 配置本身不占用名称。[PyPI 首发 OIDC](https://docs.pypi.org/trusted-publishers/creating-a-project-through-oidc/)

- 发布包内带 `ontobase/py.typed` 与 `ontobase/_native.pyi`，为 `sdk.py` 的公开同步、异步及上下文管理器和 `__init__.py` 显式导出的四个符号提供 PEP 484 注解。保留调用参数名、位置要求、关键字、默认值、异常、异步可等待结果与现有 JSON wire 表示。类型检查工具属于开发环境，运行时保持原依赖。[Python 类型信息分发规范](https://typing.python.org/en/latest/spec/distributing.html)
- 对两种最终 wheel 校验 RECORD 中的标记与桩及其文件摘要。对已安装扩展的 `Database`、`Cancellation`、`Origin` 及公开构造器、类/实例方法与桩双向比较导出集合、参数顺序、kind、是否可省略、默认值；使用 AST 与 `inspect.signature`/`__text_signature__`。验证 `Origin` 只可由宿主取得；PyO3 隐式 `Python<'_>` 不计入 Python 签名。缺失签名时增加专门的有效/无效调用测试并明确记录，不能静默略过。以隔离的静态类型检查器运行同步/异步消费者、负例和一处故意更改的签名，后者须触发失败。保留无 Python 的默认 workspace 门禁。
- Cargo 审计覆盖所有 12 个成员。11 个拟发布 crate 逐一声明或继承 description、Apache-2.0、repository、可打入的 README、keywords、crates.io 接受的 categories，保留 edition、MSRV 和一致的 path + version 约束。逐包打开 `.crate` 核对 README、Apache-2.0 完整许可文本及适用声明；当前 12 份文件清单均缺少许可正文。第 12 个 `ontobase-python` 属于 wheel 后端，基线清单**缺少** `publish = false`，二审需显式补上并做反向断言。
- 拓扑来自锁定 metadata 的 normal/build 内部边，含目标条件与可选依赖。把 dev 边单独列出，如 query 与 runtime 间的测试回边。逐包保存 `cargo +1.90.0 package --locked -p NAME --list`、实际 `.crate` 和独立解包编译结果，另检归档内路径、清单归一化、include 文件、测试源码的跨包夹具与协议资源。首次内部版本尚未登 registry 时，使用 Cargo 的多包 staging（`cargo +1.90.0 package --locked --workspace --exclude ontobase-python`）陆续验证完整归档。优先将 query、reasoner 中依赖 runtime 组装的测试迁到现有上层测试宿主，保留原断言并消除这两条 dev 回边。隔离副本仅移除这两条回边后，MSRV Cargo 已可暂存 11/11 个包；本项探针未执行归档编译，完整打包复验仍属二审。若仍需模拟 registry，在隔离临时本地索引使用**实际生成的归档和摘要**复验同一版图，报告出包、解包编译与独立 registry 就绪分别是否通过。禁止用 `--no-verify`、只列文件或只编译源码树代替发布包验证。任何作业均不调用 `cargo publish`，不要求写凭据。[Cargo 打包规范](https://doc.rust-lang.org/cargo/commands/cargo-package.html)

## 四个示例的验收契约

每个目录提供中英文运行入口、`--offline` 命令与真实模式。离线只固定模型/输入响应，实际调用已安装 wheel、已编译 CLI 和真实临时数据库。所有网络、模型与框架 SDK 均为显式选项，开发工具独立固定版本，项目锁清单不引入额外注册表包。CI 记录两端命令、功能断言、输入数、退出码。无客户端或模型的环境明示未覆盖的 GUI／在线运行。五分钟接入以干净环境、已验制品、无需密钥的预设场景计时，模型下载/授权单列。

| 目录 | 实际行为与可否证断言 |
| --- | --- |
| `mcp-client-configs/` | Claude Desktop 与 Cursor 提供本地 stdio 和回环 Bearer `POST /mcp` 配置。Claude 云端 custom connector 无法访问回环，使用本机 stdio 适配器连接本机 HTTP；Cursor 的客户端配置以指定版本实测为准。凭据取本机 `ONTOBASE_MCP_TOKEN`，示例文件和日志不含真密钥。冒烟测试覆盖两种传输、MCP 2026-07-28 发现、四工具、grammar 模板/读取、启用与禁用 scoped memory/archive 的响应，以及错误 Bearer 被拒。记录两种真实客户端的版本与成功握手；自编双传输烟测另列。现有服务端使用 `server/discover`，每请求校验协议版本。对只会 `initialize` 的客户端，在示例层进行经验证的协议适配或明确记录不兼容；仅转发字节不能完成协议转换。需求中的 `onto_ground` 对应已发布 wire 名 `onto_ground_entities`；其余依次为 `onto_expand_context`、`onto_simulate_hypothesis`、`onto_invoke_action`，同一决策保留污点 |
| `constrained-extraction-agent/` | 定义 TBox/SHACL，取固定 schema 的官方 LLGuidance Lark 并记录摘要。真实模式连接显式配置的 OpenAI-compatible 或 llama.cpp 服务，先验证该版本支持原生 Lark 约束并记录模型/请求模式。不支持时返回能力诊断；若提供显式宿主校验模式，单独标注模型生成未经原生约束。离线将相同原始 JSON 送真实宿主。坏类型、重复项、越界和伪造关系全部拒绝（拒绝数=非法输入数，非法持久事实为 0）；合法内容登记 `ExternalUntrusted`，唯一获权身份自动消歧，冲突转审，隐藏身份无泄露。分别演示两条宿主流程：独立谓词上的实体待审记录由获权的 `review_extraction` 审核；行动票据则由同进程可信 Rust 宿主持有 `ApprovalAuthority` 并调用恢复入口，重验权限和版本，同键重放返回原回执。MCP 客户端不能自签；行动批准前 guest 调用和行动业务写入均为 0。合法抽取的事实须已持久化 |
| `bitemporal-memory-telemetry/` | 创建 Episodic、Semantic、Procedural，按固定 (E,T) 验证衰减、强化与 `@immortal` 的权限界限。固化采样序列、阈值、dwell 和 max_sample_gap，断言预期状态区间和跃迁数，静默缺口不贡献 dwell，保留原始旁路回执。用 `snapshot(commit=…, valid_at=…)` / CLI `--valid-at-ns` 在半开边界两侧核对，体现 AS OF VALID TIME 语义。导出三张 Iceberg v3 表和自包含段包，在空目录移开源库、重启目标，逐项复核历史状态、记忆和湖回执。真实 Agent 通过相同接口与 MCP 观察获权结果 |
| `agent-loop-adapter/` | 真实模式将 `AsyncOntoBase` 的工具签名交给可选的实际框架/模型端，至少一条记录准确 SDK 版本与调用方式的框架适配路径。离线采用确定性工具选择器，保持相同 schema、工具执行与结果。用同一决策完成检索→展开→行动，外部证据强制 `hitl_approval_required`、guest 与写入均 0；独立可信低风险正例按幂等键只执行一次。验证并发同步调用时其他 Python 线程有进度，异步取消在提交前零发布、提交后找回原回执，关闭释放请求态 |

接口和客户端配置依据 [ADR-016](ADR-016-Protocol-and-Embedded-SDK.md)、[ADR-017](ADR-017-Plugin-Evolution-and-Extraction-Gate.md)、[LLGuidance 实测](../validation/phase1/sprint9/llguidance.md)、[Claude 本地与远程连接说明](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp) 和 [Cursor MCP 文档](https://cursor.com/docs/context/mcp)。

## 首审需裁决

1. **首次 dispatch**：采用默认分支只读手动入口的单独受审 PR，或采用隔离仓库预演后补主仓验证。分支 dry-run 与二审后批准推送的顺序保留。
2. **首发通道**：建议先在受保护的 TestPyPI 环境验证，再于未来经批准的稳定标签切至 PyPI。两个账户和 Publisher 分别配置。明确版本标签策略、项目控制权与批准人。
3. **示例兼容**：建议采用现有四工具 wire 名、Claude 的本机 stdio→HTTP 桥、真实模型端能力探测、已有受信宿主审批入口；真实客户端/框架版本与网络实测范围在二审列出。
4. **打包**：建议首版按 11 个 crates.io 候选、1 个仅随 Python wheel 分发的开源 Cargo 成员处理，允许重组测试专用依赖和外置夹具以通过解包验证，保留同等覆盖与产品图。crates.io 的实际上传与任何标签签发均需独立授权。
