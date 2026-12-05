# OntoBase 0.2 升级与恢复

[English](migration-v0.2.md)

1. 升级前用旧引擎保存并试恢复一份一致备份，记录租户、分支、源提交与 schema，保留旧可执行文件及快照引用的全部文件。
2. 用 0.2 引擎打开备份副本，对比固定历史提交上的查询和获权证明。既有 OSEG v1 图段与向量段可原样读取。首次发布扩展媒体时，本地格式标记与写入在同一事务升级；旧引擎会在开库时拒绝新标记。需要回退至 0.1 时恢复升级前的一致备份与原文件。
3. 交付分析快照时，先等待源提交的推理完成，以接收方对应的授权域导出湖快照，记录三张 Iceberg 表各自的 snapshot ID，按这些 ID 打开表元数据。交付目录可能包含未被快照引用的合法 Parquet 文件。静态副本保留导出时的授权结果，在线撤权后仍须单独管控已交付文件。
4. 恢复分支时，用备份权限将完整段包导出到新目录，在同一租户的空目标分支执行导入。请求丢失应答后，使用原幂等键和相同内容重试。断开源实例后重开目标，核对历史提交、当前分支头、证明及归档内容根。

```sh
ontobase --db source export-lake --commit "$E"
ontobase --db source lake-files --commit "$E" lake-copy
ontobase --db source export-bundle --commit "$E" backup
ontobase --db restored import-bundle --commit 0 --key restore-01 backup
```

在 shell 中将 `E` 设为源提交。段包以 BLAKE3-256 内容根绑定对象和依赖；必需对象缺失或损坏会阻止发布。写租约和审批能力由目标宿主重新签发。经外部旁路确认的原始遥测由该系统保存，应另外保留其重放数据和配置。

温列文件采用 ADR-020 的标准 VTXF v1 编码子集，本版未启用级联压缩。自定义插件可对可选归档能力返回结构化 `Unsupported`。[存储格式](adr/ADR-018-Multimodal-MUVERA-and-MRL-Segments.md) · [湖与段包契约](adr/ADR-020-Vortex-Iceberg-Lake-and-Bundle-Export.md) · [恢复实测](validation/phase1/sprint12/implementation/README.md)
