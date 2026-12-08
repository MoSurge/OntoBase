# Sprint 15 首审 · 外部插件消费者

基线为 `eca77b31858b80e72f190968f5de510be74b5d76`。在 Windows x64 MSVC 以 Rust 1.90.0 编译独立消费者。探针在 `target/s15-contracts` 生成临时清单和锁文件；运行时从产品锁复制已有版本，并检查解析到的每个注册表包及其 checksum。小型消费者实际用到产品锁中的 31 个包。[源码与摘要](consumer.json) · [编译和原始字节](consumer.log)

## 对象、授权和恢复输入

| 检查 | 输入与实测判据 |
| --- | --- |
| 六插件及四个辅助 trait | 对 10 个实际 `dyn Trait` 分别施加 `Send + Sync` 编译约束。辅助接口为 `QueryEntailment`、`QueryEvidence`、`RdfEndpointGrants`、`LakeReader`。 |
| 审批决定 | 独立消费者从同一静态 JSON 切片实例化解码泛型。正控 `String` 可编译。三份单类型负控均得到 rustc `E0277` 且命中确切类型的 `Deserialize` 约束。持有原 issuer 的克隆可以验证决定，独立创建的 issuer 验证同一决定得到 `PermissionDenied`。公开票号、可信宿主提交的决定与发送者身份分别建模。[正控](deserialize-String.log) · [ApprovalAuthority](deserialize-ApprovalAuthority.log) · [TrustedApproval](deserialize-TrustedApproval.log) · [WriteLease](deserialize-WriteLease.log) |
| 源变更与分配 | 以 Python `struct` 编写独立字节参考，与通过公开 `visit_*` 回调收集的完整字节进行比较。包括仅元数据的提交、有序插入/撤回、调换次序、空成员与原生字节兼容、两种词形及另一种 datatype、推导 FactId 分配。负时间、开放端、非 ASCII 策略命名空间、可选 PropsRef 与无符号大端字段均有样本。成员的 `terms` 在此为不透明测试载荷；真实 RDF 入库的词项编码与恢复有独立 [Sprint 14 测试](../../../sprint14/product/formats/README.md)。 |
| 段包 | 根目录覆盖全部 9 种类型。独立还原 `OntoBase/bundle-root/1`、租户和 UTF-8 分支、代次/提交/schema/检查点、规则摘要、排序目录与依赖、段 ID 和节点数，799 字节完全一致。调换目录和引用的输入次序仍验证同一个 BLAKE3 根。改变租户、根长度或引用的三个负控均被拒。 |
| 回执与租约 | 单独变化租户、分支、principal、namespace、action 或 key 都改变回执身份。租约的克隆匹配原 grant；相同字段重新 mint 的 grant 不匹配；修改克隆上的 token 也不匹配。这两种类型的逻辑身份可供后端实现，进程 grant 的指针不属于跨后端传输协议。 |

11 个固定向量（含交换两个不同 RDF 成员的顺序）的长度、SHA-256 和 BLAKE3 保存在 [consumer.json](consumer.json)。Python 参考验证原始字节和顺序。BLAKE3 结果使用产品锁中的 Rust 库计算，并与另存的 [eca77b3 固定摘要](expected-blake3.json) 逐项比对。为固定全部枚举的编码标签，字节夹具会直接构造含 `Inferred` 的 `FactChange` 并调用 visitor。真实写入另受宿主来源、权限和信任下限约束。Bundle 根验证只认证目录内容与根描述符。接收者仍需验证全部对象、引用类型、无环闭包、授权、fence 和 CAS。当前本地后端限定所有依赖为根直接引用的叶节点。[依赖关系校验](../../../../../../crates/ontobase-storage-local/src/bundle/mod.rs)

## 冻结的 v0.2 消费者

从 Git 对象 `74bec2106c424a88a1480461eda89e91329d3431` 按字节读取 12 个文件，逐个匹配 Sprint 14 归档的 SHA-256。这里采用原 Git blob 的 LF 字节，Sprint 14 Windows 旧证据是 Windows 检出时的 CRLF；两者在 [Linux 冻结清单](../../../sprint14/product/linux/final/upgrade/u7/frozen-files.json) 与 [Windows 清单](../../../sprint14/product/upgrade/windows/u7/frozen-files.json) 分列。消费方的 6 个组装测试、可互换栈的 15 个测试及 2 项标记忽略的原有负载测试均保持原样。两个新能力测试在独立测试二进制里复用上述 mock，额外检查历史授权/RDF 缺省拒绝及显式授权域的早期拒绝，避免把重复运行的 6 项组装计入新覆盖。另一个消费者直接编译六个命名 builder 字段及 builder、实例的 `Send + Sync` 约束。[本轮 Windows 原始记录](frozen.log) · [组装签名](builder.rs)

另以显式 `dyn` 入口调用相对 v0.2 新增的 11 个可选方法，逐个匹配 `Unsupported.operation`。分母包含 7 个存储方法、1 个策略方法、2 个调度方法和 1 个固定快照上的 RDF 投影方法。唯一新增的必需方法属于独立的新接口 `RdfEndpointGrants`。旧会话、旧写者与新端点授权桩含提前调用即失败的对照。日志把 11 次调用作为同一项测试打印。[缺省方法实测源码](rdf_operations.rs)

Sprint 14 双平台 old/old 与 old/candidate U7 结果属于历史证据。Sprint 15 首审只重跑当前 Windows old/candidate。候选版本升级与 Linux/Windows 替换矩阵的再次验证属于二审。[Sprint 14 U7 证据](../../../sprint14/product/upgrade/README.md)

在仓库根使用已缓存的锁定依赖复跑：

```console
python docs/validation/phase2/sprint15/preflight/contracts/run.py
python docs/validation/phase2/sprint15/preflight/contracts/frozen.py
```
