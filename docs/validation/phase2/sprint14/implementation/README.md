# Sprint 14 纵切检查 · 同槽物理值与独立来源

首审提交为 `ad4d572`。本页记录 RDF 前端接入原生写入和推理之前的检查。完整二审仍使用原有 [R/Q/U 验收矩阵](../acceptance-contract.md)。

## 同一物理槽的两种写入语义

在同一 S、P、有效起点写入 `"01"^^xsd:integer` 和 `"1"^^xsd:integer` 对应的原生值。两者的整数编码相同，来源、授权、置信度和事实号独立。在真实本地存储中，同批写入后只读出第二个事实号；只撤回第二个来源后读出零条。以同批变更驱动真实 L2 的 `p → q` 规则，单独的公开根可以推出 q，加入另一命名空间的根后，原公开证明消失。归档保留预期与实际及断言退出码 101。[Rust 观测表、源码、运行输出](host-identity/README.md)

为检验旧消费者本身期望什么，用已发布的 Windows v0.2.0 wheel 创建独立临时库，先普通写入整数 1，再以相同槽和新 FactId 写入另一份带限制标签的记录，再撤回后者。关库重开后以同一 reader 查询三个历史提交。锚定边在三次查询中均可见。E2 可读取数值和原见证，E3 和 E4 该属性均为空。该用例核对普通写者原有行为；两次写入分属不同提交。首次调试夹具因缺 `cbox` 在 schema 创建处终止，补全 schema 后获得这三项历史观测。命令为 `python docs/validation/phase2/sprint14/implementation/legacy-slot.py`。[复跑脚本](legacy-slot.py) · [wheel 散列与原始输出](legacy-slot-windows.txt)

## 需要裁决的混写与恢复契约

建议保留 v0.2 原生槽的版本替代语义，为每个 RDF 断言单独分配宿主成员身份。普通写者只更新该槽的原生成员；RDF 成员按已授权的成员身份撤回或缩短。两者在同槽共存。物理值继续用于数值 FILTER 和原生编码，RDF 项相等使用词形与 datatype。读者能否看到某条结论取决于各自完整授权的成员、前提和有效区间。

采用此方案，需要在一笔有条件的事务中提交来源成员、词项、属性/词典、原生差分和回执；L2 源增量和恢复状态须保留每个成员。旧 journal 按原生槽解释，段包和分支复制要覆盖成员历史。首次需要新表示时以同批格式标志阻止旧二进制误读；打开旧库本身应保留原格式。旧六插件可通过默认拒绝的扩展接口保持源码兼容。拟增加混写正例，在普通撤回和 RDF 单成员撤回后分别验证另一个成员、历史授权、证明分值与重开恢复。该方案尚待单独确认。[现有 L2 源身份](../../../../../crates/ontobase-reasoner/src/engine.rs) · [现有库格式检查](../../../../../crates/ontobase-storage-local/src/lib.rs)

| 混写正例（待批准后实施） | 新头与历史 E 的预期结果 |
| --- | --- |
| 原生公开根 A，加入同槽 RDF 公开根 B 和私有根 C，再仅撤回 A | 低权仍见 B 的原词形、有效片和证明；特权另见 C。旧 E 仍有 A。 |
| 仅撤回 C 或缩短其有效区间 | B 的词形与证明分数逐片保持；特权仅在 C 被移除的时间片回落至其余获权根。 |
| 原生槽只有 A，新原生写者在同槽写入另一个 FactId | 原生替换继续符合已发布 wheel 的观测。存在 RDF 成员时，替换的也是原生成员。 |
| 首次发布 B 时在持久点两侧终止，再关库重开并用原键重试 | 格式标志、成员、词典、源差分与回执全无或属于同一 E；段包恢复、历史重算与分支读取识别同一成员集合。 |

另用同一公开整数和相同快照对照已授权的 `QuerySession`。在一个库中加入 128 条与查询谓词无关的公开数据，两库在宽裕配额下得到同一结果；收紧配额后须单独核对物理访问计费。该探针为 Q5 提供预算正反对照，Q5 的 288 对隐藏哨兵仍须在产品实现后执行。[查询预算探针](query-budget/)

## 已执行的独立工程检查

- Windows 修复提交 `0f6d3e5` 的五项门禁均退出 0。无 Python 工作区测试 310 通过、0 失败、17 个按既有声明忽略。严格依赖审计在取得 RustSec 缓存锁后通过，原始首次锁错误另存。[五项命令、结果与日志散列](checkpoint-gates/results.json)
- 只读复核 `dist/v0.2/` 内全部九份文件。两份 CLI、两份 wheel 的字节数和 SHA-256 均与发布清单一致，五份配套元数据与发布标签树 `74bec21` 的文件逐字节相同。[散列与字节数](dist-integrity.json)
- 在 `0f6d3e5` 的全新 Windows 默认检出中，首次执行原版打包脚本用时 562.459 秒，退出 0。全部 11 份归档的源码提交与 LICENSE 已逐件核对，解包后所有 targets 均编译成功。此次使用独立的空 Cargo target；前一次主工作树运行写入旧预检缓存的范围已单列。[全新检出运行](windows-packaging/fresh-checkout/run.txt) · [逐包来源](windows-packaging/fresh-checkout/archive-source.json) · [首次运行记录和缓存说明](windows-packaging/README.md)
- Rust 1.90.0 在 Windows 上分别按 Windows MSVC、Linux GNU 目标解析锁定 feature 图，相对 `8dc0cbf` 的差量均为空。分别有 2,860 和 2,764 行，注册表包数 421。对照忽略工作区绝对路径和文本行尾，压缩归档保留两目标的规范化树。此项测量 Cargo 的目标依赖解析。命令为 `python docs/validation/phase2/sprint14/implementation/features.py --output target/s14-feature-proof`。[结果及 SHA-256](features-windows-host.json) · [原始树](features/)

本次停在混写契约裁决点。RDF/SPARQL 产品入口、R1/R2、Q1–Q5、U1–U7 双平台及安装后 API 矩阵仍待实施。Linux 原生打包与 PEP 561 十格验证留在产品实现后的二审。
