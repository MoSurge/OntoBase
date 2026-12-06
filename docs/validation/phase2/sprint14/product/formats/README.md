# RDF 三载体与宿主审计

二审冻结源码为 `2b9e74807c71a864254350fcd62e2918e5d8905b`。其实际 RDF Release 组件、完整 Windows wheel、受信数据库重开审计与真实 Wasm/MCP 测试均已复跑。下列四份原始输出均以 `exit=0` 结束。

- 独立 RDFLib 7.6.0 读取手写真值 36/36、W3C 输入 6/6，与两份官方 JSON-LD toRDF 默认图一致。[Release 组件与标准读者](2b9e748-rdflib.log)
- 真实产品库输出 36/36，另建 36 座空库分别导入、关闭、重开，与独立手写图逐项相符。[完整引擎与标准读者](2b9e748-database.log)
- 52 个固定负例、12 个正例、3 个额外伪造推导负例，以及 3 种载体的身份和历史权限对照。[宿主水位、恢复证书和全库审计](2b9e748-rdf-audit.log)
- 直接事实、传递推理、别名和 CONSTRUCT 的审批门禁 4/4，清洁正控实际完成 Wasm 提交。两种 MCP 传输验证范围绑定、拒绝伪造与可信审批恢复。[决策与传输](2b9e748-action.log)

### 迭代记录

| 核验对象 | 实测 |
| --- | --- |
| 三种格式的 Rust 1.90 Release 编解码与固定 W3C 语法样本 | 独立 CPython 3.13.2、RDFLib 7.6.0 读取 12 × 3 个导出，逐原词形、类型与图同构差异 0。另读 6/6 个 W3C 固定输入，两个 JSON-LD 结果与官方 N-Quads 默认图全部相符。[逐文件 SHA-256、三元组数及返回状态](reader-results.json) |
| 已安装 wheel 的真实产品导出与空库往返 | 12 个独立源库 × 3 个输出。36 个不同空库各自导入、关闭、重新打开，再导出。源与目标均由隔离的 RDFLib 进程和手写图真值对照。空图首次运行发现无数据批遭拒；零变化回执修复后重跑 36/36，差异 0。[首次结果](host-results.log) · [复跑](host-repeat.log) |
| 同标签空白节点、两个权限域和独立支撑 | 两份输入各含 `_:same`，输出两个独立节点。同一 SPO 的获权两个来源、策略与 binary16 分值在低权限下仅保留公开记录，三种格式均完成独立库重开。[宿主补充对照](roundtrip-policy-and-blank.txt) |
| 整批拒绝 | 三格式各 8 个词法/类型/额度负例，各 8 个宿主语义负例，另有 4 个 JSON-LD 负例，合计 52/52。每份失败后重开，核对 epoch、公开对照回执、受信宿主导出、未落盘的暂存词项和回执，附错误码与位置。[逐项审计](rejection-52.txt) |
| 组件边界 | 九个测试包含纳秒时区换算、i64 端点、浮点和十进制数值、词形、无网络 JSON-LD、具象化字段拒绝、重复项计费、匿名节点规范化。[实际输出](codec-tests.txt) |
| 三格式宿主正例与伪造证明 | 12 个正例包含正常多行、SHACL 最大基数边界、受管槽专用写入后更新槽外普通谓词，以及重开后同键同参返回原回执。三种格式分别追加内容可解析、前提存在但宿主无法重算的 Inferred 声明，合法前缀与伪造结论整批回滚。[逐格式实测](r2-controls.log) |
| 行动污点 | 四个独立可信宿主事件分别使用直接 RDF、传递推理、sameAs 别名、CONSTRUCT 的结果，真实 Wasm 行动均进入审批。每次 guest 调用及提交尝试均为 0，源纪元保持 3。相同模块、作用域和参数对原生获权正向 ASK 见证完成一次调用与一次提交，源纪元升至 4。[决策与 KBox 原始计数](r2-action.log) |

复跑格式组件时在仓库根目录运行下列命令。传入常规 CPython 3.13 独立 venv 中的解释器，其中安装 `rdflib==7.6.0`。脚本按首审清单核对下载文件的 SHA-256。已有本机样本时可省略 `--fetch`。Rust Release 探针编译候选树中的真实模块，产品对照则使用独立安装的完整候选 wheel。

双视图产品轮次复跑了全部 36 个导出及 36 个空库恢复对照。重复语句与逆序输入在独立重开后输出逐字节一致。[治理视图更新后实测](host-governance.log)

最终拒绝测试还逐样本比较受信后端的全范围 SPO 事实 ID、提交纪元、L2 水位与恢复证书摘要。三种载体的 8 MiB 超限样本均返回 `BudgetExceeded`，诊断明确指出首个越界字节区间 `[8388608,8388609)`。52 个固定负例、12 个正例、3 个额外伪造证明拒绝均通过，进程退出 0。[逐样本重开审计](rejection-final.log)

```text
python docs/validation/phase2/sprint14/product/formats/run.py --fetch --reader-python PATH_TO_RDFLIB_PYTHON
CANDIDATE_WHEEL_PYTHON -I docs/validation/phase2/sprint14/product/formats/db_corpus.py --reader-python PATH_TO_RDFLIB_PYTHON --output target/s14-product/formats/host-cases
cargo test --locked -p ontobase-cli-sdk --test rdf_rejection --test rdf_scope -- --nocapture
```

标准读者以 `-I -B` 在独立进程运行，检查无法导入 OntoBase，禁止网络，关闭 RDFLib 字面量归一化。比较基于 RDF term、图同构与逐字面量原词形计数，保留纳秒、同值异词和多个独立记录。[首审核对的读者环境及固定文件](../../preflight/README.md)
