# RDF 来源成员与原生槽的同键对照

在首审基线 `ad4d572` 上，把 `"01"^^xsd:integer` 与 `"1"^^xsd:integer` 分别按原生 `Int64` 编码。两条记录有相同的 S、P、物理 O 和有效区间 `[0,10)`，独立事实号为 11、12，命名空间分别是 public、private，置信度位分别是 `0x3800`、`0x3c00`。本实验直接调用现有原生存储和推理接口，用于检验将 RDF 成员直接送入这两个接口的前提。探针没有安装 RDF 产品入口。

| 观察项 | 原生路径实测 | 独立成员直接映射所需 |
| --- | --- | --- |
| E1 同批写入后的 SPO 事实号 | 12 | 11、12 |
| E2 仅撤回 12，重启后读 E2 | 空 | 11 |
| 同次重启再读历史 E1 | 12 | 11、12 |
| E1 规则 `p → q` 在 t=3 的叶句柄数 | 1 | 2 |
| 仅 public 根的正对照，低权限可见 q | 是 | 是 |
| 加入 private 后，相同读者可见 q | 否 | 是 |
| 撤回 private 后，相同读者可见 q | 否 | 是 |

底层索引按 `(scope,kind,S,P,O,~validStart,~epoch)` 定位一个版本。同一物理槽的更新也会分别经过 L2 的 `Source { triple, start }` 和 `updates.insert(slot, value)`。因此，仅在 RDF 导出时补回词形仍会遗漏公开证明。原生 v0.2 对已有槽的替换与撤回语义是既有契约，修改这部分还须考察旧 journal、检查点和六插件消费者。后续设计可以保留物理槽，并以独立、版本化的成员视图供应授权、L2 与 RDF 读写；此表的 SPO 行描述的是简单直接映射的对照，未限定新版本的底层索引必须存两行。[热索引](../../../../../../crates/ontobase-storage-local/src/index.rs) · [L2 微批归并](../../../../../../crates/ontobase-reasoner/src/engine.rs) · [L2 历史恢复](../../../../../../crates/ontobase-reasoner/src/session/materialization.rs)

在仓库根执行下列命令。脚本使用指定 Git 提交的隔离源码副本、临时数据库和锁定依赖，Cargo 离线运行。已记录的 Windows x64 MSVC / Rust 1.90.0 实测为编译成功，随后成员与证明断言失败。Cargo 退出码 101 是本次反例的观测结果。[原始输出](windows-msrv.log) · [探针](source_members.rs)

```text
python docs/validation/phase2/sprint14/implementation/host-identity/probe.py --revision ad4d572
```
