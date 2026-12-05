# Sprint 11 · 第 21–22 周验收

实现基线为 Sprint 10 合入后的 `e03d278`。本地存储和独立内存插件栈使用相同的固定输入、业务入口和递归规则。最终 Cargo.lock 与首审探针的 SHA-256 完全一致，新增注册表依赖和 deny 例外均为零。[ADR-019](../../../adr/ADR-019-Bitemporal-Agent-Memory-and-Stream-Bridge.md) · [环境](release/environment.json)

## 第二次评审实测

| 专项 | 分母与实测 | 证据 |
| --- | --- | --- |
| CHK-03 | 每栈 101 笔源提交、102 个重开后的历史截面、30,906 个有效时间点。逐点检查 Stated、Q/R 递归闭包和授权证明。A 命中 15,402 次，B 命中 15,100 次，空值 404 次；全历史累计 A/B 区间数为 2,601/2,550，差异与残留均为 0。 | [各事务截面及汇总](release/chk03.txt) |
| 100 Hz 抖动 | 每栈无故障、重开两组，每组 120,000 个唯一样本。实际源日志共 4 行、4 个源提交，写入削减 99.99667%。进入/恢复的样本序号为 17499、37499、67499、97499。4,000 < 120,000，额外、遗漏、提前、延迟、重复均为 0。 | [逐栈计数、吞吐、P95 与水位](release/telemetry.txt) |
| 旁路及游标 | 每组 31 次检查点更新，值合计 2,573 字节。有故障组含重送在内的原始应答计数为 123,233。分别在旁路确认后本地提交前、发布后应答前及恢复 dwell 期间终止子进程，重开得到与无故障组相同的两个 FactId 和区间。 | [事件与恢复](release/telemetry.txt) · [进程 I/O 计量范围](release/telemetry-io.txt) |
| 本地原子性 | 实际子进程在 SyncAll 前和应答前分别以 71、72 退出。恢复后可见完整批数分别为 0、1，同键重放后均恰有一笔源提交。另测直接、行动、抽取、媒体、条件写入、分支继承及历史迁移边界。 | [恢复专项](release/storage-recovery.txt) |
| 三层记忆 | 两套插件栈均读到情景、语义、程序三层。撤回最后来源后当前读为 0 条，旧快照仍为 3 条。本地另测 L0/封段 PPR、两个独立支撑、缩短区间、授权域轮换、免衰减与程序模板审批。 | [双栈与并发替代](release/dual-stack.txt) · [三层、衰减与来源](release/memory-tiers.txt) |
| 竞争观测 | 每栈的公开视图含 2 条独立诊断，特权视图含 5 对竞争见证。授权到期、有效期及普通 OWL 函数属性冲突均对拍通过。受管槽覆盖与隐藏证据泄漏计数为 0。 | [冲突诊断](release/observations.txt) |

100 Hz 指输入事件时间。墙钟吞吐从首样本入站计至最终水位，可重放的原始输入预先持久化。每次进入与恢复各有两次跃迁，P95 取相应两次观测的较大值。I/O 附件包含两个后端和原始夹具的 Windows 进程计数，无法按物理设备单独归因。

## 复跑

从仓库根目录执行以下命令。第一条运行双栈 CHK-03、遥测、竞争观测、三层记忆和故障恢复，包括默认忽略的大夹具。第三条运行持久化层的硬退出子进程测试。

```shell
cargo +1.90.0 test --release -p ontobase-runtime --test week14 sprint11:: -- --include-ignored --nocapture
cargo +1.90.0 test --release -p ontobase-runtime --test extraction memory_tiers_permissions_decay_temporal_proofs_and_taint -- --nocapture
cargo +1.90.0 test --release -p ontobase-storage-local --lib memory_tests:: -- --nocapture
```

五项本机门禁均以 0 退出。工作区常规测试汇总为 278 项通过、0 项失败、16 项按配置忽略。Sprint 11 的 CHK-03 与 100 Hz 大夹具在上述 Release 专项中单独执行。[fmt](gates/fmt.txt) · [Clippy](gates/clippy.txt) · [cargo-deny](gates/deny.txt) · [工作区测试](gates/test.txt) · [Rust 1.90.0 构建](gates/msrv.txt)

## 第一次评审记录

本次在独立 worktree 上，以审定的 Sprint 10 源码 `20880e5` 预检。正式开发分支以合并后的最新 `origin/develop` 为起点，迁入首审材料时重新核对 Cargo 图、锁文件与六插件契约。产品代码留待首审批准后实现。[ADR-019 提案](../../../adr/ADR-019-Bitemporal-Agent-Memory-and-Stream-Bridge.md)

| 项目 | 本次结果 |
| --- | --- |
| 依赖与许可证 | 将拟议的 runtime → memory → {traits, id} 三条依赖边放入一次性 12 成员工作区。414 个注册表锁项完全相同，MSVC 目标 373 个注册表节点的 feature 集逐项一致，新增外部包与 deny 例外均为零。[依赖图](preflight/dependency-graph.json) · [严格 cargo-deny](preflight/deny-windows.txt) |
| Rust 1.90.0 | Windows x64 MSVC 对上述工作区执行 `cargo +1.90.0 build --locked --workspace`，exit 0。探针内 memory 仅含 Cargo 所需库目标，用于验证依赖方向与 MSRV。[构建日志](preflight/msrv-windows.txt) · [环境](preflight/environment-windows.txt) · [复现方法](preflight/dependencies.md) |
| CHK-03 参考真值 | 50 次完整失效／再生效，101 个源提交、102 个事务快照、303 个业务时刻，共 30,906 组点查，加 102 个全历史视图。第二次评审逐截面对拍 Stated、递归 L2 及其支撑。 |
| 遥测参考真值 | 100 Hz 的 120,000 个样本恰有两次进入、两次恢复。要求无额外或遗漏翻转，ABox 实际行变更 W 满足 `1000 × W < 120000`，并单列旁路、游标及物理 I/O。[固定输入与验收口径](acceptance-contract.md) · [独立程序输出](preflight/fixture-oracle.json) |

请首审核对 ADR 的受管槽写权限与迟到替代边界、`@immortal` 与有界巩固强化，以及旁路中断后的确认与重放语义。引擎的写放大、L2 零残留、崩溃重启与双插件栈实测在第二次评审报送。
