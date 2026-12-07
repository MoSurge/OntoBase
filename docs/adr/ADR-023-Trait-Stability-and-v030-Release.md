# ADR-023 · 六插件源码兼容、等 Token QA 与 v0.3.0 签发边界

**状态：已接受。首审提交 `144375e`。** 基线为 PR #32 合入后的 `eca77b31858b80e72f190968f5de510be74b5d76`。本决议冻结经重编译的 Rust 消费者源码、插件行为及下表列举的持久字节协议。编译器生成的 trait-object vtable 和 Rust 内存布局不构成插件二进制 ABI。[六插件架构](ADR-001-Open-Core-Single-Core-Dual-Track.md) · [双治理视图](ADR-022-W3C-RDF-SPARQL-and-Upgrade-Compatibility.md) · [本次证据](../validation/phase2/sprint15/preflight/README.md)

## 公开接口和演进位

本 ADR 的逐项分级以附表为规范附件。它列出 `ontobase-traits` 自身声明的 10 个 trait、29 个枚举和 103 个结构体，另列运行时 builder。机器清单保留字段可见性、构造形状、每个枚举载荷、方法签名、重导出和附属命名空间。按 v0.1、v0.2、当前基线三棵 Git 树比对；v0.2 的 110 个已有 trait 方法均保留签名和默认体。[逐项分级](../validation/phase2/sprint15/preflight/traits/items.md) · [122 个方法](../validation/phase2/sprint15/preflight/traits/methods.md) · [完整公开声明](../validation/phase2/sprint15/preflight/traits/inventory.json)

| 表面 | 冻结行为和兼容扩展方式 |
| --- | --- |
| 六插件 | `StorageBackend`、`CatalogControlPlane`、`SecurityEvaluator`、`ReasoningScheduler`、`ActionRuntime`、`FederationProvider` 继续通过 `OntoBaseBuilder` 的六个具名 `Arc<dyn …>` 字段注入。保留已有必实现签名、并发边界与异步调用约定。新能力增加有明确拒绝语义的扩展方法或独立会话。 |
| 四个辅助接口 | `QueryEntailment`、`QueryEvidence`、`RdfEndpointGrants`、`LakeReader` 都须可作为 `dyn Trait + Send + Sync` 消费。固定快照、调用者授权和预算的绑定随会话生效。 |
| 29 个枚举 | 维持 6 个有限语义域（`ChangeKind`、`FactKind`、`TrustTier`、`Evidence`、`ProbabilityScope`、`ScoreOrder`）。其余已可穷举的 9 个中，3 个媒体枚举已具 V2 对应类型；`ActionRisk`、`ConflictKind`、`ConflictPolicy`、`EntailmentRead`、`LakeLayout`、`PolicyAtom` 需要扩展时建立有版本的后继接口。14 个已标 `#[non_exhaustive]` 的开放域含结构化 `Error`；保留旧载荷和单位变体的构造语法。 |
| 103 个结构体及 builder | 95 个支持下游直接构造（87 个数据记录、8 个配置），8 个全部或部分封装。保留公开字段、类型、构造方式、权限检查和缺省含义。新增配置可经新类型或方法引入。builder 的第七个必填字段同样会破坏已有字面量。 |
| 错误和授权 | 保留 `Error` 的 17 个既有变体和载荷。能力缺失、授权拒绝、过期 CAS、预算超限及超时分别处理。调用方按变体和结构化字段匹配；显示文本供诊断。新增授权方式接受前须有明确能力与安全回归。 |

**裁决 A，维持已发布形状。** 在旧枚举上补 `#[non_exhaustive]` 会使下游穷尽匹配无法编译，在公开可构造结构上增加该属性或必填字段会使现有字面量无法编译。首选在 v0.3 保留这些构造方式，将确需扩展的操作放到有版本的新类型或新会话。二审用外部消费者编译穷尽匹配、单位变体、字面量和 builder，再以冻结 v0.2 六插件源码组装两套后端。[源码兼容缺口与默认矩阵](../validation/phase2/sprint15/preflight/traits/README.md)

**裁决 B，按调用语义冻结默认行为。** 共 31 个必实现方法，91 个带默认体。其中 66 个直接返回带 operation 的 `Unsupported`，2 个先检查取消/超时再返回 `Unsupported`，7 个执行权限拒绝，16 个执行有限语义（例如返回空能力、只读投影或已验证的兼容委托）。v0.2 后新增的 12 个方法中，11 个在已有 trait 上显式默认 `Unsupported`，1 个为新 `RdfEndpointGrants` 会话的必实现方法。

**受保护证据的版本边界。** v0.2 既有写入、读取与恢复入口沿用受信插件契约。实现必须为自己接纳的受保护事实保全来源、描述符与授权见证。空库首笔写入前，完整旧实现和漏覆写证据读方法的部分实现均可合法返回空结果，宿主无法仅凭这些结果识别后者。旧接口的 110 项签名与默认行为保持冻结，默认体不产生探测副作用。U7 使用原样的六插件消费者，分别验证 composition 的 6 项和可互换栈的 15 项。

v0.3 原生后端显式提供 `ProtectedEvidenceV1`，其必实现接口成组返回来源链、描述符与授权见证。v0.3 的 RDF 读写、显式 `authorized_domain` 视图以及请求此能力的协商入口在使用受保护操作前获取该接口。缺组时返回结构化 `Unsupported`，证据读失败时传播错误。宿主在这些入口只消费协商所得的证据。保留默认 `intern_texts` 的逐项语义，原子导入走宿主事务。保留旧 `ApprovalRequired` 的停审语义，公开客户端的票号不能成为批准凭据。[默认行为逐项表](../validation/phase2/sprint15/preflight/traits/methods.md)

## 摘要、身份与受信能力

| 基线协议 | 跨后端必须一致的判据 |
| --- | --- |
| `StatedCommit::visit_recovery_v1` | 从前序 32 字节摘要、BE 的 E 与 schema 开始；依原次序写变更、显式标签、64 位 ID、4 字节谓词、定界的值、有效区间、namespace、授权标签、binary16 分值和 PropsRef。元数据提交有自己的输入，调换变更次序可改变摘要。 |
| `RdfStatedCommit::visit_recovery` | 原生部分沿用 v1。存在独立成员时追加域标识 `OntoBase/RDF/members/1`、成员数、逐成员变更及定界词项字节，使同值异词、成员身份和来源进入证书。纯原生提交保留原字节。 |
| `visit_inferred_allocation_v1` | 域标识 `OntoBase inferred identity v1`、前序摘要、S/P、长度定界 O 和已分配 FactId 构成身份记录。闭包撤回后仍保留已分配身份。 |
| `BundleManifest` | 保留 `OntoBase/bundle-root/1` 与 BLAKE3-256、目录元信息、按规范排序的描述符和引用、显式对象标签以及根排除自身摘要和长度的规则。通用目录核验之后，导入方须验证对象字节与类型、引用轮廓、全覆盖和发布 CAS。 |
| `ActionReceiptKey` / `WriteLease` | 回执身份绑定租户、分支、principal、namespace、action、幂等键；另行校验请求摘要与当前权限。租约须比较分支、generation、token 及同一进程内 grant，再验证期限和当前 fence。后端内部索引可自行编码。 |
| `ApprovalAuthority` / `TrustedApproval` | 由可信宿主签发并检查同一 issuer，恢复时再验权限与快照。三种类型（含 WriteLease）的 Serde 反序列化负例须失败，合法字符串正控须成功。 |

首审的 11/11 个向量经独立 Python BE 编码与实际 Rust visitor 逐字节核对，涵盖纯原生、独立 RDF 成员、次序变化、推导分配和段包根。Windows MSVC、Rust 1.90.0 上，10/10 个 trait object 通过并发约束编译，3 个宿主能力的反序列化负例均得到 E0277。冻结 v0.2 消费者的 12 个源码 blob 校验和相符，6/6 项组装、15/15 项替换栈通过，另有 2 项原标记忽略的负载测试。逐个动态调用 11 个新增可选方法，11/11 返回预期的 `Unsupported.operation`。二审复跑两平台新旧六插件、惰性格式门禁及移源恢复。[字节向量和身份检查](../validation/phase2/sprint15/preflight/contracts/consumer.json) · [编译与旧消费者](../validation/phase2/sprint15/preflight/contracts/README.md)

## 两项 Sprint 14 收口

1. SPARQL `REGEX` 模式项与 flags 项均要求精确的 `http://www.w3.org/2001/XMLSchema#string`。在实现阶段收紧现有模式串后缀判断；覆盖不带显式类型的字符串、显式 XSD string、另一个命名空间的同名 `#string` 和其他类型。负例在解析/绑定时拒绝，核查原始位置及零后端效果。[解析入口](../../crates/ontobase-cli-sdk/src/language/sparql/parser.rs)
2. 在两平台共用的 `release/platform_checks.py` 调用中同时传 `--typing --w3c`，对最终 CLI 与已安装 wheel 的 10 格均核对 RDF/SPARQL 及发布前后取消。以源码树外的 CPython 3.11–3.15、Windows MSVC **Release** 和 manylinux_2_28 **Release** 为准，记录 4 份受测字节的散列。主 README、中文首页和两个示例索引均补上 RDF 示例；验收四组原有离线示例及第五组 RDF/SPARQL。[平台验证](../../release/platform_checks.py) · [RDF 示例](../../examples/rdf-sparql/)

## GGUF 生成协议与评测范围

在读取生成结果前选定 Qwen 官方 `qwen2.5-1.5b-instruct-q4_k_m.gguf`。1.5B、Q4_K_M、Apache-2.0，模型仓提交为 `91cad51170dc346986eccefdc2dd33a9da36ead9`，LFS 对象 1,117,320,736 字节，SHA-256 为 `6a1a2eb6d15622bf3c96857206351ba97e1af16c30d7a74ee38970e434e9407e`。单模型可以固定 tokenizer，并在 i5-13500H 的单线程 CPU 基准上完成全部三路。推理后端仅安装于评测 venv；模型与缓存保存在未跟踪目录。[上游模型卡](https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct-GGUF/blob/91cad51170dc346986eccefdc2dd33a9da36ead9/README.md) · [许可证和权重指针](../validation/phase2/sprint15/preflight/qa/model.json)

首审按原样执行 `benches/run.py --suite qa --profile ci`。6 题 × 三路，共 18 次推理；正式 Release 为同一套基准的 24 题 × 三路。固定 seed 42、CPU、单推理线程、单 batch 线程、temperature 0、top_k 1、输出最多 96 个模型 token。对每例同时核对参考 UTF-8 字节 tokenizer 的双预算及模型 tokenizer 计数，上限分别为 800 context 和 1,152 prompt，保留样本内更小的 context 上限。评分严格解析完整输出中的一个 JSON 对象。按方法报告证据 P/R、可支持覆盖率、EM/F1、有效弃答、invalid_format、unsupported_answer_proxy 各自分母，另检查上下文、提示与原始生成中的隐藏及过期诱饵。保存每条输入、原始输出、耗时与同构无诱饵库对照。单次计时用于说明本机运行成本。[基准定义](../../benches/grounded_qa.py)

**首审实测。** 本机核验整文件 SHA-256 与模型仓 LFS 指针相同。在独立 venv 用 `llama-cpp-python 0.3.19` 完成 18/18 次生成，基准退出 0。墙钟 193.624 秒，其中生成调用合计 178.087 秒，每题三路合计 24.075–41.845 秒。实际模型 tokenizer 的 context 为 290–329 token，完整 prompt 为 357–402 token。三路证据召回均为 7/8，可支持覆盖率均为 4/5，生成 EM/F1 依次为 1/6、2/6、2/6。32/32 个诱饵正控可见；带诱饵和去诱饵库的获权结果逐例一致。检索上下文、提示、原始回答上的诱饵命中均为 0/18。[分母和原始输出](../validation/phase2/sprint15/preflight/qa/ci/qa/cases.jsonl) · [三路指标](../validation/phase2/sprint15/preflight/qa/ci/qa/summary.json) · [逐题耗时与预算](../validation/phase2/sprint15/preflight/qa/ci/probe.json)

**裁决 C，正式面板分别报告原版 raw completion 与预登记的官方模板对照。** 三路共 9/18 项格式无效，其中 5 项带 Markdown 围栏，4 项达到 96 token 输出上限。这些例子在主结果中按 0 分计入。原脚本完成 72 条正式评测；另运行 72 条统一对照，将完全相同的提示内容仅以该 GGUF 的官方 chat template 包装，使用相同模型、题集、三路、预算、解码参数和完整 JSON 判分。包装后的完整提示按两种 tokenizer 重新验预算，两组结果分别报告。保留所有原始输出和无效分母，禁止按题调整、清理输出重判或事后选择较优组。[逐条时间与停止原因](../validation/phase2/sprint15/preflight/qa/ci/timings.jsonl)

## 集成与独立签发

首审批准后统一将 `[workspace.package].version`、7 份 Cargo 清单中的 19 处内部路径依赖版本和 Python 项目版本提升至 0.3.0。更新锁中的 12 个第一方成员和内部关系，逐项核对外部 421 个包的名称、版本、来源、checksum 及 `deny.toml`。更新 CHANGELOG 的带日期章节、双语迁移/恢复与发布文档、PyPI 项目链接。旧版资产与旧消费者继续按 v0.2.0 锚点验收。

v0.2 工作流的 SBOM 政策锚点为 `8df9d590f2d1e1b9170ee179339b8642404cc002`。**v0.3 审核锚点固定为 `eca77b31858b80e72f190968f5de510be74b5d76`**。两棵树中全部 421 个外部包的名称、版本、来源及校验和相同，LF 规范化的许可政策散列亦相同。锚点独立于候选提交。首审用已有许可文本在隔离输出目录运行 `release/sbom.py`；二审从候选源码重新生成所有声明与 CycloneDX 1.5，验源包散列、各组件和许可文本。实际解包 11 个 Cargo 归档并编译全目标，Python crate 保留禁发声明。[双锚点对照](../validation/phase2/sprint15/preflight/sbom-anchors.json) · [首审 SBOM 核查](../validation/phase2/sprint15/preflight/sbom-baseline.json) · [打包验证](../../release/package_check.py)

二审绑定同一个候选 SHA，复跑五门禁、全部七套统一 Release 工作负载、v0.2.0 升级矩阵、双平台十格 wheel、双平台各 3 次 ≤300 秒的空缓存 Quickstart、全部离线示例及双语文档。完整工作负载入口为

```console
python benches/run.py --suite all --profile release --seed 42 --vector-inputs target/phase1/sprint10 --qa-model MODEL.gguf --qa-chat-template --output results/v0.3
```

**二审复跑前须隔离 Sprint 10 的结果写入。** 首审基线上的旧命令会通过 `sprint10_retrieval.rs` 的 `File::create` 把逐例 TSV 写回输入目录，即使已经指定独立的 `--output`。此命令从冻结目录只读，在当次结果目录新建所有诊断与生成文件。所有逐例与诊断输出均由本次结果目录承载。以原件前后清单和内容校验和一致作为验收条件。[Sprint 10 驱动](../../benches/sprint10/run.py) · [写出逐例结果的 Rust 测试](../../crates/ontobase-segment/tests/sprint10_retrieval.rs)

双平台 Quickstart 显式指定与候选四件制品匹配的清单；正式发布后才使用对应的公开下载地址。二审核查 wheel 实际内嵌的 README 与项目链接，并单独对正式发布日期章节调用 `release_notes("0.3.0")`。手动演练不会经过标签专用的 CHANGELOG 检查。[Quickstart 验证器](../../quickstart/verify.py) · [签发检查](../../release/publication.py)

二审批准推送后，按候选 ref 运行只读 `workflow_dispatch(dry_run=true)`，验证 preflight、workspace ×2、packages、notices、windows、linux、assemble 共 8 个成功，3 个发布作业跳过。实际测试过的 2 CLI 和 2 wheel 按 SHA-256 逐件对上最终清单，再核齐两份声明、SBOM、manifest 与 SHA256SUMS，共 9 件。托管验证完成后才向 `develop` 提 PR。签发前审查 `develop → main` 合并树中的完整 `.github/workflows/release.yml`，取代 PR #30 的只读入口。稳定标签、GitHub Release 和仓库受控渠道 TestPyPI / PyPI 由维护者单独批准。[Release 工作流](../../.github/workflows/release.yml) · [ADR-021](ADR-021-Release-Automation-and-SDK-Packaging.md)
