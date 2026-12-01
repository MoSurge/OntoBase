# ADR-016 · 面向同一快照的图语言、MCP 与 Python 嵌入接口

2026-12-02 采纳，第 15 周。基线为 Sprint 7 PR #15 合并后的 `bf262e9`。单二进制的本地组装入口选定具体插件，协议、语言和决策服务通过 `OntoBaseBuilder` 的六插件访问数据。

## 依赖与交付

命令行采用 clap 4.6.10。HTTP 复用 Tokio 1.54.1，使用 hyper 1.13.0 的 server/http1、hyper-util 0.1.21 的 tokio 和 http-body-util 0.1.5。JSON-RPC 与图语法直接映射到引擎支持的子集。Python 是独立工作区成员，默认 features 为空，打包才启用 PyO3 0.30.1 的 macros 和 abi3-py310，maturin 固定 1.16.0。发行测试覆盖常规 GIL CPython 3.11–3.15、Windows AMD64 与 manylinux glibc 2.28 x86_64。默认 Rust 测试不查找 Python。沿用原有许可证、RustSec 与重复版本策略，新增例外数必须为零。

## 语言边界

| 能力 | PGQ | GQL |
| --- | --- | --- |
| 单图语句 | SELECT 投影或星号 FROM GRAPH_TABLE(g MATCH … COLUMNS(…)) | MATCH … RETURN … |
| 固定模式 | 有谓词见证的节点、类型标签、具名边、显式入/出方向、固定多跳和共享变量内连接 | 相同 |
| 表达式 | 参数、等值、AND、目录可证明单值的属性、列别名 | 相同 |
| 限行 | ORDER BY 投影键、FETCH FIRST n ROWS ONLY | ORDER BY 投影键、LIMIT |

两种语言绑定到当前会话图 g。解析器保存错误字节区间并限制输入、嵌套与工作量；生成 1–64 个必选原子的查询模板。完全无见证的全节点枚举、可变长/最短路径、可选匹配、聚合、子查询及 DDL/DML 返回带方言、特性与位置的结构化错误。目录在固定 schema 上解析；数据值通过绑定传入。先授权并求全部模式的共同有效切片，再投影、排序与截行。历史授权遵守 ADR-014。

合法基行上的可选单值属性在缺失或未获授权的切片均投影 NULL；仅已获权的属性边界可参与历史切片。WHERE 中的等值条件须有获权见证。SDK 建模遵守 ADR-011：已有不同程序检查点时，在发布新目录头之前拒绝原地迁移，旧快照可继续读取。

## MCP 与行动证据

协议固定 MCP 2026-07-28，逐请求校验协议元数据，提供 server/discover、tools/list、tools/call。stdio 逐行传输 JSON-RPC 2.0，诊断写 stderr。Streamable HTTP 接受 POST /mcp，限制报文字节、时间、并发，验证 Origin、请求元数据和部署绑定的身份。进程内 SDK 与两种传输共用同一工具分派与领域错误。工具以 JSON Schema draft 2020-12 描述；64 位 ID 用 16 位十六进制字符串、谓词用 8 位、纳秒与纪元用经值域检查的十进制字符串。[MCP 协议](https://modelcontextprotocol.io/specification/2026-07-28)

- `onto_ground_entities` 在固定点快照按正文/向量与概念过滤返回获权候选和证据。宿主在披露前登记来源。
- `onto_expand_context` 沿用 ADR-015 的 PPR、PCST、四种求解状态，按实际 NDJSON 重计硬 Token 预算。
- `onto_simulate_hypothesis` 必须绑定目标的一端或两端。撤回/缩短以 FactId、完整三元组和原 valid_start 精确定位；缩短只前移结束点。新长词在请求内解析，所有分支的持久写为零。结果只披露获权冲突与差分。
- `onto_invoke_action` 接受固定目录动作名、焦点、参数与幂等键。宿主核对目录版本、模块摘要与 wire 参数契约，按声明类型和字段序确定性编码。缺少契约时拒绝执行。相同字段换序仍得到同一请求摘要与回执。

决策句柄绑定宿主事件、主体、租户、命名空间、权限、分支、源 E、schema 与有效时刻。披露与累积污点有同一顺序，调用前等待先前准入的读取。客户端重新开启会话、复制 ID 或提供证据清单均不能证明输入可信。来源不明的输入按 ExternalUntrusted 处理。审批决定先于 guest 与持久写；过期或身份不匹配的句柄拒绝。审批状态与已提交的幂等回执各自具有明确结果类型。

## Python 与取消

进程内 open/close 管理宿主和运行时，快照与决策固定身份、源提交及有效时点。建模与 SHACL 写入、推理等待/解释、PGQ/GQL 查询和四工具复用 Rust 门面。长同步操作释放 GIL；asyncio 取消传给对应 Rust 操作。已进入原子提交的动作凭原幂等键恢复，取消绝不把已提交效果表述为零写入。第 15 周以源码树外安装的全引擎 wheel 验收。第 16 周单独评审四维基准、Quickstart 与发布件。
