# ADR-005：废除 `32-bit SecMask`、可插拔安全评估与 AI 防注入污点升级

- **状态**：已采纳（Accepted）
- **决策日期**：2026-11-22
- **关联文档**：[02-Hybrid-Reasoning-and-Provenance.md](../architecture/02-Hybrid-Reasoning-and-Provenance.md)、[06-Ontology-Evolution-Federation-and-Agent-API.md](../architecture/06-Ontology-Evolution-Federation-and-Agent-API.md)

## 背景（Context）
1. 固定 `32-bit SecMask` 最多仅支持 32 个静态密级标签，无法满足复杂多租户与细粒度策略需求；
2. AI Agent 检索外部非结构化文本后极易遭遇**间接提示词注入（Indirect Prompt Injection）**，若缺乏底层来源信任追踪与强制风险门禁，恶意文本可能诱骗 Agent 触发自动写操作篡改核心知识库。

## 决策（Decision）
1. **可扩展权限架构（`SecurityEvaluator` Trait）**：
   - 彻底废除 `32-bit SecMask`；
   - 开源核心默认提供 `Namespace` 逻辑隔离 + 可变长 `PolicyTagSet`；
   - 通过 `SecurityEvaluator` Trait 开放可插拔的推理路径级访问控制契约，下游可无缝接入更复杂的细粒度策略引擎，确保任何可见推导结论均存在至少一条全部前提获授权的完整证明链（Inference-Proof）。
2. **分级风险行动门禁**：
   - `KBox` Action 强制声明风险等级：`READ_ONLY` / `AUTO_COMMIT` / `HITL_APPROVAL_REQUIRED`；
   - 开源核心内置同步确定性 `Wasmtime` 沙箱，并在 `OntoBase::invoke` 入口强制执行不可绕过的安全下限校验；`ActionInvocation` 强制携带 `idempotency_key`，通过 `ActionRuntime` Trait 支持下游接入异步人工审批与外部系统编排。
3. **间接提示词注入防线（TrustTier + Taint-Based Escalation）**：
   - 为所有事实与原文 Passage 标注 `TrustTier`（`SYSTEM_VERIFIED` / `USER_DIRECT` / `EXTERNAL_UNTRUSTED`）；
   - `onto_expand_context` 对验证符号三元组与外部原文做结构化边界隔离；
   - 凡决策上下文沾染 `EXTERNAL_UNTRUSTED` 来源的 `AUTO_COMMIT` Action，运行时安全门禁强制将其**污点升级为 `HITL_APPROVAL_REQUIRED`**，即使自定义插件误返回 `Allow` 也不得绕过。
