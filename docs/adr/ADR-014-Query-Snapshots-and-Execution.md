# ADR-014 · 固定快照的查询计划与执行

2026-12-01，Phase 0，Sprint 7 第 13 周。依赖基线为含 Sprint 6 的 develop（0b54f7f）。有效区间、可见证明及冲突隔离沿用 ADR-011 至 ADR-013。

## 编译与依赖边界

物理算子、RecordBatch 与联邦适配放在 ontobase-query。采用 DataFusion 54.2.0 的 catalog、common、execution、expr、physical-expr 和 physical-plan 子包，统一使用 Arrow 58.4.2，并关闭直接依赖的默认 features。Sprint 8 的语言前端可以复用相同类型和物理计划接口。第 14 周引入 Wasmtime 时单独重做审计与 MSRV 构建。

原工作区锁定 174 个包。包含 DataFusion 整包及 Wasmtime 的试选图有 418 个包、9 组重复版本。本次全平台锁文件有 352 个包、8 组重复版本。上游仍要求 datafusion-datasource、object_store 和 Arrow 的部分 I/O 功能。八组分别为 base64、foldhash、getrandom、hashbrown、lz4_flex、r-efi、rand_core 与 syn。deny.toml 为每个例外精确指定版本、引入方与上游可统一时的退出条件。保留原许可清单、漏洞审计和 warnings 升级策略。

egglog 3.0.0 关闭默认 features。其间接依赖 im-rc 15.1.0 使用 MPL-2.0+，RustSec RUSTSEC-2026-0250 标记该包缺少维护。锁文件更新时应复核上游替换进展、兼容修复与公告类别。优化器通过独立模块接收有界计划表达式，查询接口和缓存均不暴露 egglog 类型。首次 Windows x86_64 MSVC 审计及 Rust 1.90.0 构建记录见 [deny](../validation/sprint7/week13/preflight-deny.txt) 与 [MSRV](../validation/sprint7/week13/preflight-msrv.txt)。

## 读视图与插件

执行前固定租户、分支、源提交、有效时间、schema 与规则指纹。查询会话从注入的 CatalogControlPlane 读 Manifest，从 StorageBackend 打开段与 L0，用 ReasoningScheduler 绑定推导可见性，并将同一 AuthContext 交给 SecurityEvaluator。FederationProvider 解析原生 TableHandle，查询层将其桥接到快照与授权范围内的 TableProvider。ActionRuntime 留给行动执行。业务查询通过 OntoBaseBuilder 注入组装。

## 参数计划与预算

短模板走结构化 Plan Cache，缓存键覆盖分支、schema、规则指纹与模板结构。缓存内容仅为执行结构。每次执行重新绑定值、快照及权限。复杂模板通过独立有界队列进入 egglog，等价改写必须保留变量约束、证据来源及时间交集。默认优化上限为 10,000 节点和 5 ms，队列饱和或预算耗尽返回确定性保底计划。请求取消应释放排队与执行资源。

## 图连接与联邦

FreeJoinExec 在 DataFusion RecordBatch 流中执行共享变量的多路连接。访问方向根据绑定端点、谓词和度数选择；超级节点另一端有高选择性时从反向邻接表探测。段 CSR 与同一快照的 L0 共同提供邻接，原始证据标识随行保留。多条边只有在共同有效区间非空时才能组成解。访问、探测、行数、内存和时间均有硬上限。联邦表交给查询执行前必须核对快照、字段类型及访问范围。

## 第 13 周验收

Release 对照使用相同快照与参数。缓存命中 P99 小于 100 μs，优化器并发熔断时 OLTP P99 相对基线不超过 1.10 倍。超级节点出度至少 100,000、选择端至多 100，翻转后访问量至少减少 90%，P95 至少提速两倍；另测低度数对照，回退不超过 10%。两种方向与独立参考结果比较多重集、证据和有效区间。第 14 周评审范围为 PPR、PCST、行动沙箱与六插件联调。
