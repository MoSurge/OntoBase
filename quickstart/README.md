# 五分钟运行 OntoBase

准备一份本仓库源码、CPython 3.11–3.15（常规 GIL 构建，带 pip 22.3 或以上），以及与 [v0.1 制品清单](../release/v0.1/manifest.json) 匹配的 CLI 和 wheel。支持 Windows x64 与 Linux x86_64（glibc 2.28 或以上）。本示例使用三个档案节点、一个带权限的目标和一段外部审阅笔记。

将所在平台的两个发布文件按清单中的原名放入同一目录，在仓库根目录运行：

```shell
python quickstart/verify.py --artifacts ./dist/v0.1 --output quickstart-result.json
```

`--artifacts` 也接受包含同名文件的 HTTPS 镜像根地址。验证器从取得制品开始计时，逐件核对长度和 SHA-256，在临时目录创建空虚拟环境并安装 wheel 与 CLI。运行只需上述两个制品，无需 Rust 编译器、模型权重或云账号。成功退出时输出分步耗时、制品摘要、已安装许可证的摘要和断言结果。

从 GitHub Releases 下载并运行（需检出对应 `v0.1.0` 源码）：

```shell
python quickstart/verify.py --artifacts https://github.com/MoSurge/OntoBase/releases/download/v0.1.0
```

1. Python 创建本体并写入 `A → B → C`。返回边 `C → A` 在业务时间 5 失效。读者在时间 0 可以解释环产生的 `A → A`，在时间 10 可以解释 `A → C`；带私有策略的边不出现在行或证明中。第二个标题触发 SHACL，提交纪元保持原值。
2. PGQ 与 GQL 在相同快照返回相同的行和证据。示例启动独立的 `ontobase serve` 进程，通过 MCP stdio 依次定位档案、生成带硬 Token 上限的 PPR/PCST 上下文、假设撤回一条边，并请求执行审阅动作。沙盘返回两条撤回结论；宿主对受外部笔记影响的动作返回 `hitl_approval_required`。两次调用前后的本地持久日志逐字节相同。
3. 经本地操作员独立确认后，受信事件调用随仓库提供的确定性 Wasm 模块。动作增加一条仅在 `[10,11)` 生效的关系。示例在同一进程重试、关闭数据库并重开后再重放；三次使用同一幂等键，收回相同回执，源纪元只前进一步。旧快照和有效期外的视图均通过核对。

可直接阅读或改写 [Python 示例](scenario.py)、[Wasm 动作源文件](../crates/ontobase-cli-sdk/tests/fixtures/receipt.wat) 和 [MCP 工具 Schema](../crates/ontobase-cli-sdk/src/mcp/tools.json)。本例使用一次性数据库，运行结束自动清理。六次计时及各平台隔离条件见 [第 16 周实测](../docs/validation/sprint8/week16/quickstart/)。
