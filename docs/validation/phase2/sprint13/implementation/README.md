# Sprint 13 第二次评审 · 本地验证

首审基线为 `5c1a5a6`。实现提交 `104a193` 和两笔修复 `702c1ad`、`1952a6e` 均已签署 DCO。最终制品的源码提交为 `1952a6ef282af802f2958d77f31407019adf0301`，包版本为 `0.2.0`。[设计决议](../../../../adr/ADR-021-Release-Automation-and-SDK-Packaging.md)

| 项目 | 实测 | 原始记录 |
| --- | --- | --- |
| 工作区 | 五项均退出 0。无 Python 默认测试 310 通过、0 失败、17 项按仓库设置忽略 | [命令与耗时](gates/README.md) |
| 依赖与 Rust | 421 个注册表包锁条目逐字节一致；常规及构建依赖、许可证策略一致。生产路径新增 `unsafe`、`.unwrap()`、`.expect()` 各 0 处 | [Git 对象比较](gates/dependency-scope.json) |
| Cargo 包 | 11/11 个真实归档通过 Cargo 原生验证，独立解包后全目标编译退出 0。Python 成员禁发。迁移的 31 个测试保留 375 条断言 | [逐包 SHA-256、归档与编译日志](packages/README.md) |
| Windows x64 MSVC | Rust 1.90.0 构建；CPython 3.11–3.15 的 5 格均通过；三次空缓存 Quickstart 为 15.826、15.129、14.066 秒 | [wheel、类型与计时](windows/README.md) |
| Linux x86_64 | 官方 manylinux_2_28 容器、Rust 1.90.0、CPython 3.11–3.15 五格通过。CLI 和 wheel 内原生扩展的最高符号均为 GLIBC_2.28。三次空缓存 Quickstart 为 10.921、9.576、9.997 秒 | [OCI、ELF、矩阵与计时](linux/README.md) |
| Agent 示例 | 两个平台各 4/4 组从源码树外用实际 CLI、wheel 和审批宿主执行。7/7 类非法候选被拒，重开库后非法持久事实为 0，批准前 guest 调用与行动写入各 0 | [按示例列出断言](examples/README.md) |
| 工作流 | actionlint、完整 Action SHA、OCI digest、权限与发布边界静态检查及 9 个离线契约用例均通过 | [工作流实测](workflow/README.md) |

`104a193` 的一次 Windows 打包带入本地 Python 字节码缓存。最终版本显式排除缓存，同时拒绝夹带缓存的成品。保留了真实旧包被拒的记录及三个重新计算 RECORD 的污染负例。[字节码归档审计](windows/wheel-audit.json) · [旧包负例](windows/bytecode-previous-negative.txt)

在 `702c1ad` 首轮 Linux 验证中，工具解引用了 venv 的 Python 启动器，导致 mypy 使用全局解释器。修复后在五个真实 symlink 虚拟环境中验证目标前缀、静态正负例与已安装扩展的双向签名；保留了故障日志。[原始失败](linux/cp3.11-venv-negative.txt) · [解释器正反对照](linux/symlink-controls.txt)

从两平台验收清单独立核对了两件 CLI、两份 wheel 的名称、长度与 SHA-256，并按工作流组装九件本地演练资产。九件的集合摘要为 `929ace21c663f020e645090478a2a77b6fd745ecd53760151ba1dd43044af89f`。[组装命令及退出码](workflow/assembled.txt) · [最终清单](workflow/assembled-manifest.json) · [四件制品 SHA-256](workflow/assembled-SHA256SUMS)

两种 MCP 传输和标准客户端协议适配通过离线子进程实测。Claude Desktop / Cursor GUI 会话、在线模型与有凭据的框架运行仍待实机复跑。首次 GitHub 托管演练按 ADR-021 排在本次本地评审之后，TestPyPI/PyPI 的账户绑定由维护者配置。[示例操作与复跑范围](../../../../../examples/README.zh-CN.md)
