# ADR-005：废除 `32-bit SecMask`、Inference-Proof ReBAC 与 AI 防注入污点升级

- **状态**：已采纳（Accepted）
- **决策日期**：2026-11-22
- **关联文档**：[02-Hybrid-Reasoning-and-Provenance.md](../architecture/02-Hybrid-Reasoning-and-Provenance.md)、[06-Ontology-Evolution-Federation-and-Agent-API.md](../architecture/06-Ontology-Evolution-Federation-and-Agent-API.md)

## 背景（Context）
1. 早期设计的 `32-bit SecMask` 最多仅支持 32 个静态密级标签，无法满足真实企业多租户 + RBAC + ABAC + 关系权限（ReBAC）需求；
2. 早期 `KBox` 宣称在 `Wasmtime` 单一 SSI 事务中执行全部业务动作，忽视了 Wasm 无法与外部 ERP/API 共处同一 ACID 事务的物理限制，也未防范 AI Agent 检索外部非结构化文本后遭遇**间接提示词注入（Indirect Prompt Injection）**并自动改写核心库的风险。

## 决策（Decision）
1. **双轨可扩展权限架构（`SecurityEvaluator` Trait）**：
   - 彻底废除 `32-bit SecMask`；
   - **开源单机版**：`Namespace` 隔离 + 可变长 `PolicyTagSet`；
   - **商业集群版**：`Per-Tenant TBox` + BYOK KMS + **Inference-Proof ReBAC**（直接复用 OntoBase 增量图索引运行 Zanzibar 风格关系权限判定，在读路径确保每条可见推导结论至少存在一条全部前提获授权的完整证明链）。
2. **分级风险行动层与外部补偿事务**：
   - `KBox` Action 强制声明风险等级：`READ_ONLY` / `AUTO_COMMIT` / `HITL_APPROVAL_REQUIRED`；
   - 纯本体内部状态变迁在 `Wasmtime` 确定性事务中完成；外部系统调用统一采用 **Transactional Outbox + Durable Worker + Saga 补偿事务**；
   - 高危动作自动运行 `What-If` 影响面报告并挂起至 **HITL 人工审批**（乐观锁校验快照版本后恢复）。
3. **间接提示词注入防线（TrustTier + Taint-Based Escalation）**：
   - 为所有事实与原文 Passage 标注 `TrustTier`（`SYSTEM_VERIFIED` / `USER_DIRECT` / `EXTERNAL_UNTRUSTED`）；
   - `onto_expand_context` 对验证符号三元组与外部原文做结构化边界隔离；
   - 凡决策上下文沾染 `EXTERNAL_UNTRUSTED` 来源的 `AUTO_COMMIT` Action，策略引擎强制**污点升级为 `HITL_APPROVAL_REQUIRED`**。
