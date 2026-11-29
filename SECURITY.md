# Security Policy

## 核心安全设计承诺

OntoBase 面向高合规企业与自主 AI Agent 场景，将以下四项视为一等安全边界（详见 [ADR-005](./docs/adr/ADR-005-Security-ReBAC-And-Taint-Escalation.md)）：

1. **Inference-Proof 防推理越权**：任何规则推导结论在读路径上均严格校验底层前提权限（OSS: 可变长 `PolicyTagSet`；Enterprise: Zanzibar 风格 ReBAC 关系权限图），严禁通过多跳推理侧信道泄露无权读取的源事实；
2. **增量删除权限一致性**：增量推理内部态严禁提前吸收丢弃权限单项式，防止删除某条前提后出现权限回退错误或残留越权；
3. **Indirect Prompt Injection 污点隔离**：所有外部非结构化事实/Passage 强制标记 `TrustTier::ExternalUntrusted`，任何上下文受外部污点影响的自动 Action 均强制升级至 `HITL_APPROVAL_REQUIRED`；
4. **Wasmtime 确定性沙箱**：所有 `KBox` 业务逻辑运行在内存与指令配额受限的 `Wasmtime` 沙箱中，无宿主文件系统或裸网络逃逸权限。

## 漏洞上报流程

如发现安全漏洞（特别是推理越权绕过、ReBAC 策略绕过、Wasmtime 沙箱逃逸、MCP 权限校验缺陷或反序列化 DoS 漏洞），请**切勿**直接提交公开 GitHub Issue：

- 请通过 GitHub Security Advisories（Private Vulnerability Reporting）或发送加密邮件至维护团队安全邮箱；
- 我们承诺在 **48 小时** 内确认受理，并在完成修复与回归测试后协调披露时间线。
