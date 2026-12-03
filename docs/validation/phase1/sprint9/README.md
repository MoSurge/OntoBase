# Sprint 9 第 17–18 周本地评审

Windows x64 MSVC，业务实现基于首审提交 `5a576f0`。工作区门禁使用稳定版 rustfmt、Clippy、cargo-deny 和 Rust 1.90.0 构建及测试。Cargo.lock 对已有包增加依赖边，注册表包版本及 deny.toml 例外清单沿用首审基线。

| 验收 | 可复核的原始输出 |
| --- | --- |
| 格式、全部目标静态检查、严格依赖审计、工作区测试、MSRV 编译 | [fmt](fmt-windows.txt) · [Clippy](clippy-windows.txt) · [deny](deny-windows.txt) · [test](test-windows.txt) · [MSRV](msrv-windows.txt) |
| 真实 Rust 导出到官方 LLGuidance 1.9.1，字符掩码、EOS 与整数边界 | [版本、命令与采样口径](llguidance.md) · [Release 输出](llguidance-release.txt) |
| CHK-08，按唯一案例计数，两种入口共用同一批 1,000 条输入 | [含逐例裁决的重开库审计](extraction-release.txt) · [模型与语料生成规则](../../../../crates/ontobase-runtime/tests/chk08/) |
| 分支身份及删除、schema CAS、fencing、旧插件、段包与授权差异 | [本地后端与独立内存插件](catalog-contracts.txt) |
| 票号与可信批准分离、当前写权和回执读权、双传输同一决策及来源撤回 | [协议与六插件 Release 输出](mcp-release.txt) · [KBox 审批专项](approval-release.txt) |
| Windows 离线安装 `cp310-abi3` wheel、同步及异步 Python、真实 CLI 的抽取与幂等重放 | [产物 SHA-256、命令与实测输出](sdk-release.txt) |

### 重跑 CHK-08

先安装 [固定的官方消费端](llguidance.md)，并将 `ONTOBASE_LLG_PYTHON` 指向该环境的解释器。从仓库根目录运行下列命令。工作区常规测试不需要 Python。

```shell
cargo +1.90.0 test --release -p ontobase-runtime --test extraction -- --include-ignored --nocapture
cargo +1.90.0 test --release -p ontobase-cli-sdk --test mcp_contract -- --nocapture
cargo +1.90.0 test --release -p ontobase-kbox --test sandbox ticket_recovery -- --nocapture
```

CHK-08 包括十个类别各 100 条。目标类选择拒绝 100 条，官方字节掩码与 EOS 校验拒绝 567 条。通过 EOS 的 333 条中，宿主在规范值去重检查时拒绝 33 条，在图约束、来源或授权检查时拒绝 300 条。绕过解码器直接提交同一批原始文档时，宿主也拒绝了全部 1,000 条。重开后，特权视图下 11 个物理键空间的键数与 BLAKE3 摘要一致，源纪元、原有 Stated 行及 Inferred 集合一致。新建、归并、待审、冲突、独立来源、撤回和同键重放均有单独的合法对照。

内容寻址段包的分块传输、验证及原子发布接口由内存插件验收。跨实例本地导出、导入命令安排在 Sprint 12。[ADR-017](../../../adr/ADR-017-Plugin-Evolution-and-Extraction-Gate.md)
