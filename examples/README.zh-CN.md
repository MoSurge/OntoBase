# OntoBase Agent 示例

支持标准 CPython 3.11–3.15、Windows x64 和 Linux x86_64（glibc 2.28+）。在仓库根目录执行下列命令。安装与平台匹配的 wheel，并将同版本 `ontobase` CLI 加入 PATH。本地安装命令为 `python -m pip install <wheel文件>`；PyPI 首发后可使用 `python -m pip install ontobase`。[正式制品](https://github.com/MoSurge/OntoBase/releases/latest) · [English](README.md)

## 五分钟接入

```shell
python examples/agent-loop-adapter/run.py --offline
python examples/mcp-client-configs/run.py --offline --cli ontobase
```

第一条通过已安装的引擎执行异步 Agent 工具循环。第二条真实启动 stdio 与回环 HTTP 服务。两者均使用独立临时数据库，离线执行不需要 API Key、模型或额外框架 SDK。小型本体与 Wasm 夹具随源码提供。

## Claude Desktop 与 Cursor

先在一个新目录建立演示库，再生成当前机器的配置。命令输出租户 7、源提交和有效时刻。

```shell
python examples/mcp-client-configs/run.py --seed-db demo-db
python examples/mcp-client-configs/configure.py --db demo-db --tenant 7
```

将输出的 `mcpServers.ontobase` 条目合并到 Claude Desktop 的 MCP 配置或 Cursor 的 `.cursor/mcp.json`，重新载入客户端。适配器通过 stdio 启动本地 CLI。请客户端在样例返回的提交和时刻调用 `onto_ground_entities` 搜索 “Archived”，随后将返回的 `context_id` 传给 `onto_expand_context` 和 `onto_invoke_action`，沿用同一份授权与来源。一个本地数据库目录只交给一个正在运行的服务。

若已有回环 HTTP 服务，将同一 `ONTOBASE_MCP_TOKEN` 配置到服务端与本地客户端的进程环境中。在一个终端启动服务，另一个终端渲染配置：

```shell
ontobase --db demo-db --tenant 7 serve --listen 127.0.0.1:8467 --memory --archives
python examples/mcp-client-configs/configure.py --url http://127.0.0.1:8467/mcp
```

配置生成器使用本机实际路径，令牌不会写入输出。手工模板见 [Claude Desktop](mcp-client-configs/claude-desktop.json) 和 [Cursor](mcp-client-configs/cursor.json)。

| 客户端或链路 | 能力 | 验证范围 |
| --- | --- | --- |
| 本地 initialize 客户端 → stdio 适配器 → 原生 stdio 或 HTTP | 支持握手、initialized 通知、ping、工具发现/调用、资源发现/模板/读取。转换协议版本、请求元数据和 HTTP 头，解码 SSE 的单条结果，为客户端同时提供结构化结果与文本。 | 双传输实跑 2025-11-25 握手、全部四工具及 grammar；直接探测记忆/归档扩展的作用域，错误 Bearer 返回 401。 |
| Claude Desktop / Cursor GUI | 两种上游均可通过本机 stdio 适配器使用。Claude 云侧远程 connector 无法连接用户机器上的回环地址。 | 已提供配置；具体版本的 GUI 握手待实机复跑。 |
| 原生 OntoBase 客户端 | 使用 `2026-07-28` 与 `server/discover`。记忆与归档方法仅在服务端绑定的租户作用域下发现。 | 离线覆盖扩展发现。initialize 适配器对外开放标准工具与资源子集。 |

适配器串行处理请求，支持的版本在 [bridge.py](mcp-client-configs/bridge.py) 中列出。资源订阅、批请求、sampling 与运行中取消不在适配范围。[MCP 生命周期](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle) · [Claude 连接器文档](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp) · [Cursor MCP](https://cursor.com/docs/context/mcp)

## 受限抽取与双重审核

可信审查程序使用 Rust 1.90.0 构建一次。首次编译引擎的耗时另计。

```shell
cargo +1.90.0 build --locked --release -p ontobase-cli-sdk --example review_host
python examples/constrained-extraction-agent/run.py --offline --host target/release/examples/review_host
```

Windows 使用 `review_host.exe`，设置了 Cargo 输出目录时使用对应路径。示例建立 TBox/SHACL，导出 LLGuidance 原生 Lark，传递原始候选 JSON。7 个非法样例均被拒，重开后确认未产生非法提交。合法关系带外部污点，规范身份键与获权类型证据匹配后合并；单凭相似度的候选独立待审。两份仅隐藏身份键不同的数据库给出完全相同的公开抽取回执。可信 Rust 宿主先用 `review_extraction` 审核身份，再于同进程处理独立的行动票据。检查真实 KBox guest/提交计数、分支头、错误签发方拒绝及幂等重放。

```shell
python examples/constrained-extraction-agent/run.py --endpoint http://127.0.0.1:8080/v1 --model local --host target/release/examples/review_host
```

真实模式需要支持 LLGuidance 和 `grammar` 请求字段的 llama.cpp/OpenAI 兼容 chat endpoint，先用随机字面量测试服务端是否确实应用此约束，再提交实际导出的文法。端点需要凭据时使用 `ONTOBASE_MODEL_KEY`。宿主仍对生成结果逐项验证，两个审核决定通过本地终端分别确认；离线临时夹具使用确定性的模拟审批决定。请将该可执行文件及其审批能力留在宿主，勿注册为模型工具。在线生成需配置相应服务。[llama.cpp 集成](https://github.com/ggml-org/llama.cpp/blob/master/docs/llguidance.md)

## 双时态记忆与遥测

```shell
python examples/bitemporal-memory-telemetry/run.py --offline
python examples/bitemporal-memory-telemetry/run.py --serve --cli ontobase
```

运维笔记经过情景、语义和程序记忆巩固。示例比较一天后的权重，并检查声明 `@immortal` 的程序谓词。156 条带抖动样本只发布进入与恢复两次跃迁，连续两条高值后的 60 ns 缺口触发显式重启要求，处理游标和分支头保持原值。独立命名空间无法读取永生记录。6 个带权限的双时态点查覆盖半开区间与旧事务视图。随后导出三张 Iceberg 表与自包含段包，移除源库，在新目录恢复并重启，对拍历史查询。真实模式 `--serve` 将恢复库以原生 MCP stdio 暴露给 Agent，连接期间临时目录保持有效，诊断写 stderr。

## 异步 Agent 框架

```shell
python examples/agent-loop-adapter/run.py --offline
python -m pip install "openai-agents==0.26.2"
python examples/agent-loop-adapter/run.py --model MODEL_NAME
```

在隔离环境安装可选的 OpenAI Agents SDK 和 OntoBase wheel，配置模型凭据并替换模型名。真实模式用 `function_tool` 注册三个异步工具，以 `Runner.run` 运行。示例在宿主绑定数据库作用域与决策句柄，两个模式使用相同的工具函数。离线覆盖污点升级、独立操作者正对照及重放、同步调用释放 GIL、异步等待取消，以及持久化前取消零发布、发布后取消取回原回执两条边界。外部服务调用待配置模型后复跑。[Agents SDK Runner](https://openai.github.io/openai-agents-python/ref/run/)

## 一键复跑四组离线契约

```shell
python examples/run.py --offline --cli ontobase --host target/release/examples/review_host --output results/examples.json
```

报告逐项记录子进程退出码、耗时、断言、两个可执行文件的摘要与已安装原生扩展摘要。所有离线用例均在本机运行。

## RDF 交换与 SPARQL

安装匹配版本的 wheel，然后用候选 CLI 核验三种序列化、历史查询、调用者作用域及空库往返。[中文 RDF 示例](rdf-sparql/README.zh-CN.md)

~~~shell
python examples/rdf-sparql/run.py --cli PATH_TO_ONTOBASE
~~~
