# 五分钟运行 OntoBase

[English](README.md)

准备与制品匹配的源码、带 pip 22.3 或以上的常规 CPython 3.11–3.15，以及 匹配的 v0.3 候选清单 中对应平台的 CLI 与 wheel。支持 Windows x64 及 glibc 2.28 或以上的 Linux x86_64。两个制品均包含引擎，示例可在无 Rust 编译器和无模型权重的机器上运行。

保留两个制品的原始文件名，放入同一目录，在仓库根目录运行以下命令。

```shell
python quickstart/verify.py --artifacts ./dist/v0.3 --manifest release/v0.3/manifest.json --output quickstart-result.json
```

`--artifacts` 也支持包含同名制品的 HTTPS 镜像。计时从复制或下载制品之前开始。验证器逐件核对大小与 SHA-256，创建空主目录、缓存、数据库和虚拟环境，离线安装 wheel，并检查 CLI 与 wheel 的版本。结果记录各阶段耗时、制品与许可证摘要和下列检查。每次时限为 300 秒。

1. 创建档案与带有效期的环。写入第二个标题触发 SHACL 拒绝，提交纪元保持原值。PGQ 与 GQL 在同一快照返回相同获权行，可在两个业务时刻核对环上的推导证明。
2. 启动独立 CLI，通过 MCP stdio 定位实体、按 Token 预算扩展 PPR/PCST 上下文，并模拟撤回一条边。受外部 Passage 影响的行动进入审批。另一次独立操作员决策运行示例 Wasm，跨重启重放幂等键返回原回执，历史查询结果保持一致。
3. 从 Passage 抽取身份并重放同一请求，查询命名向量槽并核对类型与向量证据。将情景记忆巩固为语义和过程记忆，向迟滞桥接器输入十二个遥测样本，观察一次进入和一次恢复。
4. 导出当前授权范围内的三张 Iceberg v3 表，检查指定快照 ID、行血缘、两层 Avro 清单与 Parquet、Puffin 文件标记。导出自包含段包并移除源库、原始遥测与交付文件，在空实例中导入并重开。对拍两次历史提交的有界路径端点、向量槽、三层记忆及湖回执，再重放最后一个样本验证去重。

[图与 MCP 示例](scenario.py) 和 [Phase 1 示例](phase1.py) 使用一次性数据库。平台计时归档于 [RC 实测目录](../docs/validation/phase1/v0.2-rc/)，独立标准读者的整表读取与 Vortex 互操作日志见 [Sprint 12 验收](../docs/validation/phase1/sprint12/)。
