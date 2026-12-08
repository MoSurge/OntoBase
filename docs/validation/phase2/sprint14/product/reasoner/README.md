# RDF 成员、授权证明与冲突隔离探针

在仓库根目录运行下列命令可复现本页结果。脚本使用 Rust 1.90.0、工作区锁文件和离线缓存，分别记录推理器、查询会话和冲突策略探针的 stdout、stderr、耗时及退出码。本轮记录来自 Windows x64 MSVC。[复跑脚本](run.py) · [命令与退出码](results.json)

```console
python docs/validation/phase2/sprint14/product/reasoner/run.py
```

## 已执行的独立回归

- 推理器套件覆盖普通多值槽内的原生替换与独立 RDF 证据撤回、不同原词形、同一规范值的独立证明、隐藏高分撤回后的低权投影、带环随机插删、历史证书、重开和分支复制。测试直接比对源成员和证明叶的 FactId、分值、有效区间、词项字节及证书；原生历史证书有独立兼容用例。[reasoner.log](reasoner.log)
- 查询会话使用两座临时本地库。A 库只有公开原根；B 库额外写入同谓词的 160 条记录，其中 80 条需要私有标签，另 80 条在相同命名空间与标签下没有获权区间。测试逐项比对两库的可见事实、三个证明切片及剩余候选预算。拟加入的第二个独立 RDF 根只在预演中出现；分支头、水位和成员查询均复核持久状态未变。[session.log](session.log)

## 双视图与历史对照

每种约束建立单独的真实本地库。租户为 12、命名空间为 `graph`、有效点为 1、冲突策略为 `QUARANTINE_BOTH`。E1 安装约束；E2 写入公开成员 2；E3 新增成员 3，要求 `staff`。两成员有效期均为 `[0,20)`，低权调用者在有效点有权读取成员 2。函数属性组使用同一主体的两个不同目标；不相交类组使用同一主体的两个类断言。原始观测在同一历史提交比较 PGQ/GQL 共用的 `QuerySession::execute(QueryRelation::Ontology)` 与 `QueryEngine::open_rdf` 的已授权根投影。[入口关闭前的原始观测](quarantine-before-guard.log) · [夹具及查询源码](../../../../../../crates/ontobase-runtime/tests/query_session/rdf_query_scope.rs)

| 约束 | 提交 | 调用者 | Native 行数 | RDF Stated 行数 |
|---|---|---|---:|---:|
| functionalProperty | E2 | 低权 | 1 | 1 |
| functionalProperty | E3 | 低权 | 0 | 1 |
| functionalProperty | E3 | staff | 0 | 0 |
| disjointWith | E2 | 低权 | 1 | 1 |
| disjointWith | E3 | 低权 | 0 | 1 |
| disjointWith | E3 | staff | 0 | 0 |

6 组原始观测中有 2 组跨视图行数不同。正式接口保留默认全局治理，`authorized_domain` 显式选择按调用者获权根重新求值。当前在两座同 schema、相同提交号和成员数的库中比较两种约束，控制库的新成员使用无关主体，实验库使用同一主体。E2 低权、E3 低权及 E3 高权各跑点查和全历史，两个视图共 48 组；同一视图内 Native 与 RDF 的行数、起点和终点逐组对拍。[quarantine.log](quarantine.log)

```console
cargo +1.90.0 test --locked --offline -p ontobase-runtime --test query_session rdf_hidden_functional_competitor_probe -- --nocapture
```

## Q1 四入口

每个视图运行 8 个模板 × 3 个历史 E × 2 个调用者 × 8 种有效时间 × 4 个入口，共 1,536 次逻辑查询。Native 入口执行授权 `QuerySession` 扫描，再由独立区间计算逐端点比较相同绑定与重数。直接模式比对见证 FactId 集合；有界可达按端点集合比对，并要求返回见证全部在该时间片获权、能连接给定锚点与输出。PGQ/GQL 的十六进制节点 ID 与 SPARQL 的 IRI 通过库中已写入的标识断言对应。额外回归检查身份已知但无权读取的零跳锚点、五项请求预算拒绝及随后正常请求。[Q1 夹具](../../../../../../crates/ontobase-cli-sdk/tests/rdf_differential.rs) · [q1.log](q1.log)

独立冲突对照使用第 4 纳秒的同一快照，实际调用 Native、PGQ、GQL、SPARQL，并解析 N-Triples 导出的具象化断言。函数属性的两个目标和不相交类的两个类型均属于同一主体。公开成员 31 在 E3 生效；E4 加入要求 `staff` 的竞争成员 32。每种约束比对 2 个提交 × 2 个权限 × 2 个视图 × 5 个入口，共 80 个观察，均核对精确主体和 `[4,5)` 时间片。四查询入口比对见证 ID，导出另核对断言种类和 binary16 置信度。[五入口夹具](../../../../../../crates/ontobase-cli-sdk/tests/rdf_differential/contest.rs) · [逐组输出](q1.log)

| 固定快照 | 调用者 | 全局视图的五入口行数 | 授权域视图的五入口行数 |
|---|---|---|---|
| E3，公开成员 | 两种权限 | 1 / 1 / 1 / 1 / 1 | 1 / 1 / 1 / 1 / 1 |
| E4，存在隐藏竞争 | 低权 | 0 / 0 / 0 / 0 / 0 | 1 / 1 / 1 / 1 / 1 |
| E4，存在隐藏竞争 | staff | 0 / 0 / 0 / 0 / 0 | 0 / 0 / 0 / 0 / 0 |

## R2 首次发布中断

N-Triples、Turtle、JSON-LD 各在独立进程停止两次。每个输入含两条不同主语的 Stated 断言，共用一条长字符串词典值。测试二进制在宿主调用 `StorageBackend::commit_rdf` 前或从该调用返回、提交 L2 通知前直接退出。父进程重开磁盘库，核对分支头、事实、词典、RDF 源日志、回执与恢复水位，再以同键同参重试两次，要求最终只有一个来源提交。底层 M4 另在 Fjall 同一 WAL 批 `SyncAll` 紧前和紧后精确切断并核对格式标记及旧读者。[R2 夹具](../../../../../../crates/ontobase-cli-sdk/src/interop/import_crash.rs) · [r2-crash.log](r2-crash.log) · [M4 存储日志](../storage/mixed-members-windows.txt)
