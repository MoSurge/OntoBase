# Sprint 14 · RDF、SPARQL 与旧消费者验收

产品源码为 `2b9e748`，设计决议为 `6ddbf1e`。消费者测试提交 `147fd0f`、`e628069` 补充了五入口冲突、发布时取消、隐藏空白节点和历史到期对照。两平台的最终归档与 Windows 五项门禁基于 `e628069`。默认 `global` 延续 v0.2 的全局隔离。需要隐藏数据对行数、分值、证明、诊断与预算状态均无影响的读者显式选择 `authorized_domain`。[ADR-022](../../../../adr/ADR-022-W3C-RDF-SPARQL-and-Upgrade-Compatibility.md) · [验收契约](../acceptance-contract.md)

| 验收对象 | 原始材料与复跑入口 |
| --- | --- |
| 同槽混写、首次 RDF 发布与重启 | [首次 WAL 提交两侧终止、真实旧 CLI 与格式标记](storage/mixed-members-windows.txt)；[原库、分支、移源恢复后的 84 个历史/权限截面](storage/mixed-historical-proofs-windows.txt)；[40 标签、共享前缀的隐藏兄弟及重建](storage/grant-trie-windows.txt) |
| R1、R2 | [RDFLib 7.6.0 三载体真值、空库重开、52 份拒绝/12 个正例、伪造推导与真实行动](formats/README.md)；[三格式共六次进程中断](reasoner/r2-crash.log) |
| Q1 | [每个治理视图 1,536 次四入口对拍](reasoner/q1.log)；[两种约束、固定历史切片的 Native 与 RDF 读视图](reasoner/quarantine.log)；[同一夹具的原始跨视图差异](reasoner/quarantine-before-guard.log) |
| Q2–Q4 | [通过安装后的 wheel 比对 34 个点查与历史结果及探针配额边界](query/q2.md)；[历史 OPTIONAL 手算补集、14 组 Unicode/CRLF 定位拒绝及 WAL 核查](query/public-contract.log)；[时态代数单测](query/algebra.log)；[查询与交换复跑入口](query/run.py) |
| CONSTRUCT 的输出授权 | 两座真实库、两种治理视图、5 个时间选择。低权对隐藏目标均返回零行，获权读者仅在共同区间 `[4,6)` 得到 3 行。分别核对 WHERE 和模板目标任一侧为外部证据时的污点、实际 FactId 对与源纪元。请求预算 12 返回全部 3 行，11 返回结构化预算错误且无部分结果。[独立宿主实测](query/construct-authority.log) · [离线复跑](query/consumer/run.py) |
| Q5 | [288 对完整序列化结果](query/q5.log)。三个源 E、八种有效时间、三种导出和九种查询。在同一请求上限 2,048 下，实验库另含 2,049 条隐藏记录；特权、其他租户与其他分支单独核对可见正例。首次夹具将竞争目标经同一条等价边连通，按语义没有函数冲突；修正后分别验证冲突和等价桥。 |
| U1–U7 | [旧制品、冻结消费者与重跑命令](upgrade/README.md)；[Windows 直读与移源恢复](upgrade/windows/old-candidate.json)；[Windows U7](upgrade/windows/u7/default-unsupported.txt)；[Linux 直读与移源恢复](linux/final/upgrade/old-candidate.json)；[Linux U7](linux/final/upgrade/u7/default-unsupported.txt) |
| 签名、依赖与本机门禁 | [逐平台 Cargo feature 差量及 421 包核对](gates/dependencies.json)；[新增生产 Rust 审计](gates/source-audit.json)；[fmt](gates/fmt-final.txt)、[Clippy](gates/clippy-final.txt)、[cargo-deny](gates/deny-final.txt)、[无 Python 默认工作区测试](gates/test-no-python-final.txt)、[Rust 1.90.0](gates/msrv-final.txt) |
| 面向消费者的包 | [Windows 十一份归档](gates/windows-packages/results.json)与[Linux 十一份归档](linux/final/packages/results.json)含实际 SHA-256 与解包后全部 targets 的编译结果。[Windows CPython 五格原始日志](windows/2b9e748/)与[Linux CPython 五格原始日志](linux/final/)逐格安装完整引擎，并核对 PEP 561 类型、宿主接口与取消边界。 |

Windows 的 3.11.9、3.12.10、3.13.2、3.14.10 和 3.15.2 五格使用同一对 Rust 1.90 MSVC dev profile 制品，每格最终退出码均为 0。`verify.py` 将每个安装日志的 CLI 和 wheel SHA-256 与冻结源码 `2b9e748` 的构建记录逐一对照，同时核对真实解释器版本、原生扩展签名、9 个静态类型负例，以及 RDF 导入发布两侧的异步取消回执。[Windows 验收索引](windows/README.md) · [构建记录与双制品 SHA-256](windows/2b9e748-build.log)

Linux 使用本机隔离虚拟机中的官方 `manylinux_2_28_x86_64` 镜像，digest 为 `sha256:d325f4e0a9735c2dd2f37e20ebd5e3c062ad21de0f33cdb8b932d094662f0c05`。构建工具为原生 x86_64 Rust 1.90.0。原始归档与 wheel 日志列出程序实际读取的文件和退出状态。仓库中冻结的六插件消费者对候选 API 重编译；已有 Wasm 模块在旧库重开时通过宿主摘要复核。[Linux 工具链](linux/final/environment.txt) · [安装后验证驱动](../../../../../quickstart/wheel_matrix.py)

Linux 的 [3.11.18](linux/final/3.11.log)、[3.12.16](linux/final/3.12.log)、[3.13.18](linux/final/3.13.log)、[3.14.10](linux/final/3.14.log) 与 [3.15.2](linux/final/3.15.log) 均使用同一对 release profile 制品，通过与 Windows 相同的 PEP 561、完整引擎与发布边界取消测试。CLI 的 SHA-256 为 `615255f62c131d0f580d2f9f28f04e9bc46362ca4fa1fcf23e6b5aec4641d23b`，wheel 为 `35aa7a7bede5b77aa965a330cd4fef6decb63812da3637dc31d1a11abe32e1aa`。升级回归另行记录并核对了同一对指纹。[Linux 构建](linux/final/native.txt) · [升级制品校验](linux/final/upgrade/old-candidate.json)

从仓库根运行 `python docs/validation/phase2/sprint14/product/verify.py` 可核对最终门禁、平台、归档与对拍分母。五项门禁均退出 0。无 Python 工作区测试为 356 通过、0 失败、17 个按标记忽略。双平台归档的内嵌提交和 SHA-256 均核对了 11/11。RDF 和 SPARQL 支持范围以 ADR 的冻结子集为准，v0.3.0 的发布签发属于 Sprint 15。[统一核验结果](verification.json) · [Windows 归档来源](gates/windows-packages/revisions.json) · [Linux 归档来源](linux/final/packages/revisions.json)

Windows 首次归档校验在 Cargo 解包暂存注册表中的 `ontobase-id` 时报告 `no hash listed`。临时索引、归档字节和依赖方锁文件三处的 SHA-256 均为 `324c18ab0f9eb5847b672c8b47d1d1d1b2232e30dd810aad34954779b1b588bd`。原始输出未保留底层系统错误码。让同一离线命令使用可写的本机 Cargo 缓存后通过了该解包步骤。[首次归档日志](gates/windows-packages-sandbox.txt) · [复跑日志](gates/windows-packages/archives.txt)

Q5 将一个只向特权读者开放的 RDF 空白节点连到 `urn:hidden:target`，再用 `ISBLANK` 核实该节点的实际 RDF 词项。扩展夹具的首次运行在两库对齐源提交时失败，A 的三个 E 为 3、4、5，B 为 4、5、6。原因是向 A 导入空文档只产生回执。最终夹具让两库在该步各写一条相同策略下的时钟控制记录。两库都使用 E4、E5、E6 做 288 对比较。隐藏名与未知名另做 4 次低权对照，公开边的闭合、缩短和完全撤回另在两库分别核对历史与到期点。[Q5 逐提交日志](query/q5.log)
