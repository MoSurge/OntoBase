# Sprint 11 · 第 21–22 周首审

本次在独立 worktree 上，以审定的 Sprint 10 源码 `20880e5` 预检。正式开发分支以合并后的最新 `origin/develop` 为起点，迁入首审材料时重新核对 Cargo 图、锁文件与六插件契约。产品代码留待首审批准后实现。[ADR-019 提案](../../../adr/ADR-019-Bitemporal-Agent-Memory-and-Stream-Bridge.md)

| 项目 | 本次结果 |
| --- | --- |
| 依赖与许可证 | 将拟议的 runtime → memory → {traits, id} 三条依赖边放入一次性 12 成员工作区。414 个注册表锁项完全相同，MSVC 目标 373 个注册表节点的 feature 集逐项一致，新增外部包与 deny 例外均为零。[依赖图](preflight/dependency-graph.json) · [严格 cargo-deny](preflight/deny-windows.txt) |
| Rust 1.90.0 | Windows x64 MSVC 对上述工作区执行 `cargo +1.90.0 build --locked --workspace`，exit 0。探针内 memory 仅含 Cargo 所需库目标，用于验证依赖方向与 MSRV。[构建日志](preflight/msrv-windows.txt) · [环境](preflight/environment-windows.txt) · [复现方法](preflight/dependencies.md) |
| CHK-03 参考真值 | 50 次完整失效／再生效，101 个源提交、102 个事务快照、303 个业务时刻，共 30,906 组点查，加 102 个全历史视图。第二次评审逐截面对拍 Stated、递归 L2 及其支撑。 |
| 遥测参考真值 | 100 Hz 的 120,000 个样本恰有两次进入、两次恢复。要求无额外或遗漏翻转，ABox 实际行变更 W 满足 `1000 × W < 120000`，并单列旁路、游标及物理 I/O。[固定输入与验收口径](acceptance-contract.md) · [独立程序输出](preflight/fixture-oracle.json) |

请首审核对 ADR 的受管槽写权限与迟到替代边界、`@immortal` 与有界巩固强化，以及旁路中断后的确认与重放语义。引擎的写放大、L2 零残留、崩溃重启与双插件栈实测在第二次评审报送。
