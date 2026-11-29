# Contributing to OntoBase

感谢你关注并参与 **OntoBase** 的建设！

本仓库（`ontobase`）是 **100% Apache-2.0 开源核心主仓库**，采用物理双仓 Open-Core 模式：所有核心引擎与插件 Trait 均在本仓库完全公开演进；商业集群扩展位于独立的下游私有仓库，仅通过 `crates/ontobase-traits` 与 `OntoBaseBuilder` 依赖组合本仓库。

---

## 贡献前必读

1. 请先通读 [AGENTS.md](./AGENTS.md) 中的架构红线、编码契约与测试门禁；
2. 任何涉及物理文件格式、编码位宽、Trait 签名或推理算法语义的重大变更，必须先在 `docs/adr/` 提交一份新的 **ADR（Architecture Decision Record）** 讨论通过后再提交实现代码；
3. **许可证洁净要求**：所有新增第三方依赖必须符合 [`deny.toml`](./deny.toml) 允许列表（严禁引入 GPL / AGPL / LGPL / SSPL 依赖）；
4. 严禁在未附带可复现 Benchmark 脚本与硬件口径说明的前提下，在文档或 PR 中宣称性能倍增数字。

---

## 开发工作流、DCO 签名与 Commit 规范

1. **DCO（Developer Certificate of Origin）**：所有 Commit 必须使用 `git commit -s` 添加 `Signed-off-by:` 声明，确认你有权以 Apache-2.0 许可提交该贡献；
2. 采用 [Conventional Commits](https://www.conventionalcommits.org/) 规范：
   - `feat(reasoner): implement FBF backward check pruning for cyclic SCC`
   - `fix(id): enforce zero-padded lexicographical order for 0x20 inline strings`
   - `perf(segment): add AVX-512 VPOPCNTDQ kernel for 2-bit Extended RaBitQ`
   - `docs(adr): add ADR-006 for Vortex columnar compaction thresholds`
   - `bench(eval): add cyclic equity-holding churn benchmark harness`

### PR 检查清单
- [ ] 所有 Commit 已附带 DCO `Signed-off-by`（`git commit -s`）
- [ ] 已运行 `cargo fmt --all -- --check` 且无差异
- [ ] 已运行 `cargo clippy --workspace --all-targets -- -D warnings` 且零警告
- [ ] 已运行 `cargo deny check` 且零许可证/依赖告警
- [ ] 已运行 `cargo test --workspace` 且全部通过
- [ ] 涉及推理/存储/权限改动已补充对应的 Property Test 或回归测试
