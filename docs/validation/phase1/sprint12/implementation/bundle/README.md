# 全量段包与记忆恢复验收

从仓库根目录运行以下命令。Python 进程测试使用同一检出版本的原生 SDK 和 Release CLI。Windows 可将最后一行的二进制路径换为 `target/release/ontobase.exe`。

```sh
cargo test --release -p ontobase-storage-local --lib bundle::tests:: -- --nocapture
cargo test --release -p ontobase-runtime --test week14 bundle_lake_ -- --nocapture
cargo test --release -p ontobase-cli-sdk --test catalog_diff bundle_ -- --nocapture
cargo test --release -p ontobase-cli-sdk --test mcp_contract exposed_memory_operations -- --nocapture
cargo test --release -p ontobase-runtime --test week14 three_memory_tiers_across_injected_stacks -- --nocapture
python crates/ontobase-python/tests/memory_contract.py --binary target/release/ontobase
```

六项 Release 专项的最终退出码均为 0。B4 中三个故障注入子进程按预期退出 72，父进程重开数据库并核对发布结果。

| 检查 | 观测口径 | 原始记录 |
| --- | --- | --- |
| B1 / B2 存储历史 | 删除源库后重开。4 个事务截面 × 9 个有效时刻选择 × 5 类读结果，共 180 项；包含 SPO、POS、OSP、L0 邻接增量和跨模态增量。单独核对长词典串、属性、段内容校验和及节点数。 | [存储回归](storage-release.txt) |
| B2 获权查询、检索、解释和撤回 | 4 个历史提交及后续撤回、重读旧快照，两种读者，8 个有效时刻与全历史，共 816 项源 / 目标投影。其中 192 项实际调用全文与稠密向量引擎，比较排序、精确浮点位、实体及其证据。8 个段的第 0 号节点互异。单独比较 PGQ、GQL、PPR、PCST、冲突、别名、闭包和证明，目标递归事实用独立集合遍历核对。 | [授权回归](authorized-release.txt) |
| B1 / B2 冷湖 | 打包 78 个文件、删除源库、重开并读取 3 个发布根；故意扣留 1 文件时发布数为 0。独立 Iceberg Java 1.12.0 对恢复的 3 表 × 3 代 × 2 种侧车模式共 18 次表级读取，核对 40 行。 | [恢复](lake-release.txt) · [独立标准读者](../cold/windows/restored-iceberg.log) |
| B3 语义依赖与证书 | 重建各级 BLAKE3 内容地址，分别删除词典行、属性和事务日志。另一组夹具保持可解析的根目录，检查缺失前提、分配器水位、基线、投影增量摘要、外部恢复证书版本及悬空证据根。每个证书负例均重开核对 head 和推理水位。 | [损坏与对照](storage-release.txt) |
| B4 中断与幂等 | 子进程分别在暂存中、发布前、提交后应答前退出 72，重新打开的头分别为 0、0、3，三者都能恢复到 3；双发布者竞争只有一次发布。同键异参、重叠冲突字节、跨租户、代际变化和伪造租约分别执行断言。 | [进程中断](storage-release.txt) |
| 记忆和遥测 | Python、CLI、stdio、HTTP 各跑 3 次受管槽变化、3 层记忆、3 次收回前后及历史召回、6 个样本。另从段包导入到新库，删除原库与原始遥测目录，重新绑定空目录，核对两个读者的 4 个历史投影，重复序列 5 后推进到 6。 | [四种入口与恢复](memory-transports-release.txt) · [原始分区断言](authorized-release.txt) |
| 两个插件栈 | 两种 MCP 传输各连接本地与独立内存栈，分别验证能力发现、读取、未绑定源、未授权写和客户端路径共 20 项，并比较事务头。两个栈的原生生命周期分别返回 3 层记忆；撤回后当前视图各为 0 项，历史视图各保留 3 项。 | [双栈 MCP](memory-stacks-release.txt) · [三层记忆正对照](memory-native-stacks-release.txt) |

### 范围与持久性

导出固定同一租户、分支、代际与事务头。首次获取完整归档需要当前头的全历史管理权限；源对象固定后可继续按原标识分页传输。导入目标为空分支。段、湖文件与原始遥测样本以不可变文件暂存，只有最终受租约保护的批提交能发布历史状态与同键回执。

本地目录保留退役名称以供历史读者使用。B4 分别验证退役后在原目录尝试重用名称会拒绝，以及在另一空目录重建同名新代际时，旧版本凭据无法向新目标导入。

`OntoBase/bundle-root/1` 用标签 8 表示湖文件。受托本地遥测原始序列保存在已有增量日志对象的子表 21，并核对分区摘要、连续性、各检查点的源前缀。恢复桥接用原租户、分支名、代际和受托配置重新绑定。若历史桥接检查点引用产品无法取得的外部原始数据，导出会返回结构化 `Unsupported`。在途旁路确认与本地发布仍遵循 ADR-019 的两阶段顺序。

便携推理恢复支持现有 v1 证书。导入先验证每个历史 E 的 Stated 事务、派生身份分配及 Inferred 区间净变化，再在私有校验库验证词典、图、L0 和湖依赖。外部证书格式需要匹配的受托验证器。归档内容与回执均保持分支作用域。
