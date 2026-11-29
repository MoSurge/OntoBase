# ADR-003：SCC 缩点分层混合增量推理（DBSP + FBF）与可逆证明袋半环

- **状态**：已采纳（Accepted）
- **决策日期**：2026-11-22
- **关联文档**：[02-Hybrid-Reasoning-and-Provenance.md](../architecture/02-Hybrid-Reasoning-and-Provenance.md)

## 背景（Context）
早期方案存在三处严重数学缺陷：
1. 企图用单层 DBSP Z-set 整数计数维护带环传递闭包——在存在环路 $R \to A \leftrightarrow B$ 时，删除 $R \to A$ 后 $A, B$ 互相支撑权重永不为 0，产生**自支撑幽灵环 Bug**；
2. 将 Noisy-OR ($a \oplus b = a + b - ab$) 与乘法 ($a \otimes b = ab$) 误作交换半环——但 $a(b+c-bc) \neq ab + ac - a^2bc$，**违反分配律**且在共享前提下重复虚高打分；
3. 在增量维护中间态直接应用吸收律或仅保留 $\max$ 极值——幂等算子无减法逆元，删除路径后无法恢复被覆盖/吸收的次优证据或权限分支。

## 决策（Decision）
1. **Tarjan SCC 缩点分层调度**：
   - `RBox` 编译器在注册期将规则依赖图缩点为严格无环的 **Condensation DAG**，每个微批严格按拓扑序逐层推进，层间仅传递收敛后的净 Z-set 差分；
   - **平凡 SCC（无环/有界跳数规则）** → 编译为标准 **DBSP Z-set** 增量电路（$O(\Delta)$ 且计数严格成立）；
   - **非平凡 SCC（带环递归/传递闭包）** → 编译为 **RDFox 同款 FBF（Forward/Backward/Forward）** 增量引擎（局部反向证伪天然斩断幽灵环，且无 Differential Dataflow 嵌套迭代 Trace 的 $5\times \sim 10\times$ 内存膨胀，保障开源单机版低内存稳定运行）。
2. **代数严密半环 + 统一可逆证明袋**：
   - 物化层默认采用严格满足分配律的 **Viterbi $(\max, \times)$ / Gödel $(\max, \min)$ / Tropical $(\min, +)$** 半环；
   - L2 内部状态统一维护紧凑的 **可逆计数证明袋（Counted Proof Bag）**（同时服务置信度与权限单项式），严禁在增量态提前吸收或丢弃次优分值；仅在面向读路径的 `Inferred` 视图投影极值与吸收化简；
   - 高合规精确去重概率融合通过查询侧 **Top-$k$ Proofs + WMC（SDD 知识编译）** 按需计算。
3. **自适应大簇 `owl:sameAs`**：小等价簇（$|E| \le 8$）读时别名展开；大等价簇（$|E| > 8$）由 L2 自动在 `Inferred` 区物化规范代表元融合投影视图，兼顾读性能与 100% 无损拆分。

## 否决的替代方案（Alternatives Rejected）
- **全量采用 DBSP Nested Streams / FlowLog**：带环 Trace 内存开销过高，不适合 16–64GB 单机与嵌入式运行环境（列入远期可选评估）。
- **传统 DRed 全量过删**：在稠密图删除时回溯与重导开销过高，劣于 FBF 的局部反向剪枝。
