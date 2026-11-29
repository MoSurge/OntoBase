# ADR-007 · Sprint 1 插件契约定稿

**状态**　已采纳。补充 ADR-006。

- 调用方创建 `ActionInvocation` 时提供幂等键，同一逻辑动作重试时复用该键。后端可通过只读访问器取得原值。[MCP 行动契约](../architecture/06-Ontology-Evolution-Federation-and-Agent-API.md)
- `SnapshotView.valid_at` 为 `Some(t)` 时读取业务时刻 `t` 的截面，为 `None` 时读取指定分支与事务快照内可见的全部有效区间。
- `FederationProvider::resolve_table_provider` 可异步获取远程元数据，继续返回原生 `TableHandle`。`ValueType`、`ActionOutcome` 和 `ActionGateDecision` 允许添加变体。运行时仅对明确放行的决定执行动作。
