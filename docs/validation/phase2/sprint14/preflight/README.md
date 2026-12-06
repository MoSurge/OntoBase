# Sprint 14 首审 · 基线与可移植格式探针

测试基线为 `8dc0cbf567568b59427e2073b794df9aa98e91a2`，Git tree 为 `76a18651dfc95dc8bdb46a4323796cdb001d350e`。这是 PR #31 合入后的 `origin/develop`。本地 `develop` 快进后创建 `feat/sprint14-rdf-sparql-compat`，已合入的本地 Sprint 13 分支已删除。[ADR-022 首审选项](../../../../adr/ADR-022-W3C-RDF-SPARQL-and-Upgrade-Compatibility.md) · [文法、依赖路线、配额与人日](grammar.md) · [二审验收契约](../acceptance-contract.md)

## 本机门禁

Windows x64 MSVC。stable 为 Rust 1.100.1，MSRV 为 1.90.0，cargo-deny 为 0.22.2。产品锁有 421 个注册表包，12 个工作区成员，11 个可发布。构建、打包和探针的临时输出统一在独立目录或系统临时目录；`target/release/`、`target/phase1/sprint10/`、`target/s12-fixtures/table-reader/` 和 `dist/v0.2/` 保留原位。[工具版本、锁文件及许可策略指纹](gates/environment.json)

| 基线命令 | 退出码 | 实测 |
| --- | ---: | --- |
| `cargo fmt --all -- --check` | 0 | [格式检查](gates/fmt.txt) |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | 0 | [全部 targets](gates/clippy.txt) |
| `cargo deny check --deny warnings` | 0 | [advisories、bans、licenses、sources 均通过](gates/deny.txt) |
| `cargo test --locked --workspace` | 0 | 无 Python 的默认配置，310 passed、0 failed、17 ignored。[原始测试输出](gates/test-no-python.txt) |
| `cargo +1.90.0 build --locked --workspace` | 0 | [MSRV 构建](gates/msrv.txt) |

**Cargo 归档。** 当前 Windows 工作树首轮 `cargo package` 成功，随后 `release/package_check.py` 对比根许可证与归档内副本时退出 1。根许可证为 LF，成员副本为 CRLF，二者在 Git 中为同一内容。复验从同一 SHA 单独检出干净 LF 源码，在 Rust 1.90.0 上用原脚本离线生成、检查并解包编译 **11/11** 份真实归档的全部 targets，退出 0；`ontobase-python` 的 `publish=false` 反向断言通过。各包的源提交和 SHA-256 已逐件核对。[首次失败与行尾对比](gates/license-checkouts.json) · [复验命令和出口](gates/packages.txt) · [逐包清单](gates/archive-verification/results.json) · [门禁汇总](gates/results.json)

## 独立读者与旧制品

- CPython 3.13.2、RDFLib 7.6.0、pyparsing 3.2.5。用仅安装标准读者的 venv 从临时工作目录执行 `python -I <repo>/docs/validation/phase2/sprint14/preflight/reader/verify.py`。探针拒绝加载 OntoBase、禁止 socket，保留原字面量词形。三个**手写**文件各以一个空白断言节点描述一条测量及其纳秒区间。三次均与独立构造的 13 个三元组逐项图同构，退出 0。可用 `python -m pip install rdflib==7.6.0 pyparsing==3.2.5` 在独立 venv 准备读者。[三格式与真值脚本](reader/) · [逐文件 SHA-256 和结果](reader/reader.log.txt)
- 已钉住 W3C 两个仓库的提交、三个 manifest、六个输入和两个官方预期结果。独立读者解析 6/6，两个 JSON-LD 默认图对官方 N-Quads 为 2/2；两个 Turtle 前缀声明样本预期为空图。二审用相同输入检验产品，并用实际产品导出执行 R1 的 36 例读回与 36 次空库往返。[逐例输入、期望与摘要](w3c-corpus.json)
- `dist/v0.2/` 中 4/4 个 CLI/wheel 的字节数和 SHA-256 与发布清单吻合，5/5 个元数据文件与 `v0.2.0` 标签中原始 Git blob 的内容吻合。另在源码树外的临时 venv 离线安装已发布 Windows wheel，用两个独立进程创建及重开空库，两次均观察到源提交 0。以仓库根为起点可运行 `python -I docs/validation/phase2/sprint14/preflight/old-consumer.py`。兼容验收还需在候选引擎上运行两平台 U1–U7。[制品逐项核验](upgrade-assets.json) · [Windows 旧消费者日志](old-consumer-windows.txt)

首审选择零新产品依赖路线，仅在验收工具环境使用 RDFLib。首审没有引入外部 RDF/SPARQL crate，因而没有此类 crate 的双平台编译结论。第二次评审使用真实产品、Windows MSVC 与 Linux glibc 2.28 运行冻结的回归。
