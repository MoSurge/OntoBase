# 湖快照、段包与有界图查询

在有数据的本地分支选择已完成推理的源提交 `E`。湖快照覆盖该调用者可见的业务时间历史，包含三份 Iceberg v3 表、对齐视图和 Puffin 字段索引。命令返回内容根以及各表的 snapshot ID。使用标准 Iceberg 读者打开交付目录内各表的 metadata JSON，按回执中的对应 ID 固定版本。

```sh
ontobase --db source export-lake --commit "$E"
ontobase --db source inspect-lake --commit "$E"
ontobase --db source lake-files --commit "$E" lake-copy
```

完整分支备份需要独立备份权限，包含历史、未封段写入与恢复推理所需的证据。用新的交付目录备份，再向同一租户的空目标执行一次恢复。应答丢失时重复原命令，同键同参数取回原回执。恢复后原有事实、快照与证明保留源身份，租约和进程内授权需由目标宿主签发。

```sh
ontobase --db source export-bundle --commit "$E" backup
ontobase --db restored import-bundle --commit 0 --key restore-01 backup
```

Python 的同步及异步快照提供 `export_lake()`、`inspect_lake()`、`lake_files(directory)`、`export_bundle(directory)` 和 `import_bundle(directory, key=...)`。归档使用 `db.snapshot(commit=E)`。记忆和遥测操作在固定有效时刻上采用 `snapshot.memory(operation)`，例如 `{"op":"telemetry_receipt","partition":"sensor-01"}`。本地宿主通过 `bind_stream` 或 CLI 的 `--stream-config` 绑定采样阈值与原始明细目录。

MCP 在受托宿主启用 `serve --archives` 后，通过 stdio 与 Streamable HTTP 的 `server/discover` 宣告 `io.ontobase/archive-v1`。调用 `ontobase/archive` 时提交十进制字符串 `commit` 和 `operation`。普通湖交付使用 `open_lake_files`，完整备份使用 `export_bundle`。两者均通过 `read_chunk` 按清单摘要、偏移和长度下载，随后 `close`。单块最大 262,144 字节，线上数据使用无填充 base64url。MCP 分发可移植的逻辑 URI 目录；本地 `lake-files` 则将标准引用绑定到选择的交付位置。

恢复使用 `begin_import`、`stage_chunk`、`import_bundle`。持久发布请求先取得宿主的管理动作句柄，通过 `onto_invoke_action` 按该句柄与幂等键申请审批，再由持有可信批准能力的宿主复核身份、权限、分支代际及源版本。所有句柄只在签发服务及其绑定的授权范围内有效。公开调用传入服务器路径、写租约或额外字段会收到结构化诊断。遥测写入另由宿主显式启用 `--memory --memory-writes`。

用 `ontobase --db source ground --commit "$E" --valid-at-ns 0 query.json` 可从 CLI 执行获权的文本或多模型检索。`query.json` 接受与 `onto_ground_entities` 的 `query` 相同的对象，例如 `{"text":"archive"}`。Python 的 `Decision.ground(query)` 和 MCP 决策会话同时保留命中证据供后续展开与行动。

PGQ 与 GQL 的重复路径接受一个有向谓词，起点或终点必须绑定到调用者可见的实体。用十六进制实体 ID 传入 `$anchor`，例如 `MATCH (a)-[:knows*0..3]->(b) WHERE a=$anchor RETURN b ORDER BY b`。上下界均为常量且满足 `0 ≤ m ≤ n ≤ 8`。只有各跳在同一时间片内同时有效、且其证据均获权时才返回端点。零跳同样检查锚点可见性。
