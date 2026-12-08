# RDF 交换与 SPARQL

安装本次候选 wheel 后运行 `python examples/rdf-sparql/run.py --cli 本地可执行文件`。脚本在临时库声明整型谓词，导入 Turtle，核验同值异词的两个对象、三种输出、异步点查、历史快照和独立授权域。传入 CLI 后还会对照查询结果，并把 N-Triples 导出还原到空库。

使用 `serve --w3c` 打开 MCP 只读扩展。客户端发现 `io.ontobase/w3c-v1`，通过 `ontobase/w3c` 的 `sparql`、`export_rdf` 取得绑定调用者与快照的制品句柄，以 `read_chunk` 分块读取。宿主可通过 `DecisionService::offer_rdf_import` 为指定作用域暂存导入字节，再用 `onto_invoke_action` 和 `import_rdf` 请求审批。可信审批方在同进程核验并恢复执行。

[English](README.md)

当查询或导出将用于行动时，读取请求应携带该决策已有的服务端 `context_id`。宿主先把实际披露字节与信任等级绑定到该决策，再签发句柄。定点正向基本图模式 ASK 为真时可按获权见证继承信任。完整结果集、空答复和依赖未绑定值的条件也可能影响决策，按外部输入进入审批。远程客户端始终以外部信任级别开始。

`query`（GQL、PGQ）、`sparql` 与 `export-rdf` 支持 `--consistency-view global`（默认）及 `--consistency-view authorized_domain`。Python 快照方法使用同名关键字参数 `consistency_view`。全局视图执行数据库已有的冲突治理。授权域视图按调用者在指定快照可读取的证据判定冲突。MCP 在签发 SPARQL 或 RDF 句柄时绑定视图；切换视图时重新申请结果。
