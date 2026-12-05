# ADR-020 · Vortex 温列块、Iceberg v3 冷湖与可验证段包

**状态为已接受。** 合并基线为 `abd3da2`（Wasmtime 36.0.24），两条分项夹具已在 `c44faf3` 复审通过。下列决定适用于产品锁与写入路径；最终 RC 另行签发。[专项契约](../validation/phase1/sprint12/acceptance-contract.md) · [独立读者与双平台夹具记录](../validation/phase1/sprint12/fixture-review/README.md)

冷湖使用精确版本 Parquet 58.4.2（禁用默认 feature，只启用 arrow）和 parquet-variant 58.4.2（禁用默认 feature）。注册表包从 414 增至 421。`ordered-float@3.9.2` 是此次唯一新增重复版本例外，由 parquet → thrift 0.23.0 引入。上游移除或统一 3.x 后，删除该记录，须在双平台严格审计返回 0 且独立 Iceberg 双快照、行血缘与 Puffin 互读对照通过后退出。沿用原许可证及安全公告策略。

温层采用纯安全 Rust 实现的 VTXF v1 标准子集。编码及布局只使用官方注册标识。新增类型列须由独立官方 Vortex 0.69.0 逐值读回，产品支持范围与 W4 实测分别记录。发布级验收仅统计产品导出文件。

产品写者使用 Flat 与 Chunked 布局及标准 struct、primitive、bool、varbin、decimal、list 编码。支持 UInt32/64、Int32/64、Float64、Boolean、UTF-8、二进制、Decimal128（精度 1–38、尺度 0–精度）、可空列与深度至 8 的列表。纳秒使用有符号 64 位整数。每块上限 65,536 行，每文件上限 256 块、512 列和 256 MiB。当前轮廓未启用级联压缩。读者将文件载入对齐缓冲并核验全文件摘要，列投影共享可直通的 Arrow payload；全文件校验耗时计入读取口径。

### 首审批复与实施顺序

全量 Vortex/Iceberg/Parquet 组合已拒绝。允许在两个独立的工作区副本中分别验证最小 v3 冷湖写者和纯 Rust Vortex 温块。冷湖以外部 Iceberg 表扫描在两代快照读到 Variant 和继承行血缘为门；温层以官方 Vortex 读者在独立进程读回遥测与宽对象为门。候选依赖接受合并基线原策略双平台审计，任何精确重复版本例外逐项报复审。以下首审数据保留原提交及其时点。

复审放行后，先交付冷湖三表、温列块及单次目录 CAS，再交付全新实例段包恢复与 B1–B4，随后接入 CLI/MCP/Python 和有可见锚点的单谓词有界路径，最后运行统一基准并提交第二次实现评审。PGQ/GQL 范围已批准为显式常量 `0 ≤ m ≤ n ≤ 8`，输出获权可达端点及共同有效时间片。RC 另验发布候选后签发。

## 首审时的依赖实测与候选路线（历史记录）

1. 注册表快照中的 Vortex 0.96.0 和 Iceberg 0.11.0 均声明 Rust 1.95。实测集成候选为 `vortex=0.69.0`（files、tokio）、`iceberg=0.8.0`（storage-fs）、`parquet=58.4.2`（arrow）、`parquet-variant=58.4.2` 与 Arrow 58.4.2。保留基线工作区的真实锁依赖和原 `deny.toml`。Iceberg 内部仍要求 Arrow/Parquet 57。两个主版本的 Arrow 数组不能直接作为同一个 Rust 类型传递。[注册表选样](../validation/phase1/sprint12/preflight/windows/registry-survey.txt) · [精确 feature](../validation/phase1/sprint12/preflight/combined.toml)
2. **该组合已触发停审。** 严格审计报告 37 组重复包。Vortex 链引入的 enum-iterator 2.3.0 和 enum-iterator-derive 1.5.0 使用策略未放行的 0BSD，另有 webpki-roots 1.0.12 的 CDLA-Permissive-2.0。新引入的 quick-xml 0.38.4 命中 RUSTSEC-2026-0194、0195。仅引入 Parquet/Variant 的独立子集仍因 thrift 0.23.0 要求的 ordered-float 3.9.2 与基线 5.5.1 重复而失败。该首审时点曾阻止全量集成及子集进入产品锁。[集成审计原文](../validation/phase1/sprint12/preflight/windows/combined-deny.txt) · [列文件子集审计](../validation/phase1/sprint12/preflight/windows/columnar-deny.txt)
3. **基线另有独立阻断。** Sprint 11 的 GitHub Push CI 在完全未加入湖依赖的 `fe1e0f4` 上报告已锁定的 Wasmtime 36.0.23 命中九项 2026-12-04 公告。36.x 各项修复区间的共同下界为 36.0.24。已获单独授权在 Sprint 11 更新精确锁、复验沙箱/两平台/MSRV/严格审计并重新走 Push CI。这里的探针锁和审计结果都固定在修复前的 SHA。修复 Wasmtime 后仍须解决湖候选自身的审计和格式问题。[Sprint 11 审计作业](https://github.com/MoSurge/OntoBase/actions/runs/47451387580/job/145453763829) · [RustSec 公告](https://github.com/RustSec/advisory-db/blob/main/crates/wasmtime/RUSTSEC-2026-0633.md)

| 首审选项 | 验证与止损条件 |
| --- | --- |
| **建议优先试验最小标准写者** | 先在隔离包使用已审基础库做一个仅支持本地、append-only、不可变文件的标准 v3 快照。范围限于 v3 metadata/行身份、无压缩 Avro manifest list/manifests、所需有类型 Parquet 数据页与标准 Variant，以及 Puffin 容器。优先使用通过原策略的小型 Rust 编解码组件；任何增量依赖先跑同锁双平台。第一项里程碑是独立标准写者/读者的双向小夹具及两平台审计，之后才接产品。若实现负担或格式风险不可接受，停在夹具复评。 |
| **Vortex 温层单独设门** | 检查经上游修复、兼容 Arrow 58 与 MSRV 的 Vortex 版本或可审计的最小标准编码子集，首个样例须能被独立官方 Vortex 读者识别并重读遥测和宽对象，覆盖损坏拒绝及 Arrow 所有权。此路线仍需相同双平台准入。若没有合格实现，延期温层并保留 RC 缺口，任何范围变更另报审批。 |
| **等待上游后重探** | 保留本次锁、诊断与读者真值，待上游 Arrow 主版本、原生工具链、许可证与安全依赖有可验证的交集时复测。一次完整的新证据包须把 v3 Variant 表写出、读回和平台交付贯通。外部 Spark/DuckDB/官方 Vortex 工具用于互操作验收；将它们打包或作为产品运行时需单独通过分发、许可和平台审查。 |

首审选择了前两条分项夹具路线，批准下述三表发布与可移植备份范围，并将 PGQ/GQL 扩展排在段包恢复之后。完整湖格式与温层两项均保留在 v0.2.0 RC 验收表。

**平台与独立读者的证据。** Windows x64 MSVC 的 Rust 1.90.0 编译了完整候选。Linux x86_64 glibc 2.28 的 GCC 8.3 C-only 客机在 `custom-labels 0.4.6` 构建脚本调用 `c++` 时退出 101，因此不能签发完整组合的 ELF/ABI 结论。列文件子集在两平台均用 Rust 1.90.0 写出逐字节相同的 527 B Parquet，Linux 子集探针 ELF 引用的最高符号为 GLIBC_2.28。Windows 独立 DuckDB 1.5.3 验证三种实值与字段 ID，Linux 独立 DuckDB 亦参与跨读。Iceberg 0.8.0 的 schema API 缺少 Variant，补齐 C++ 也不能解决该语义与严格审计阻断。独立核验同时读取了上游空快照 v3 元数据和 Java 生成的双 blob Puffin 夹具。[跨读程序、来源及哈希](../validation/phase1/sprint12/preflight/standards-support.md) · [平台日志索引](../validation/phase1/sprint12/README.md)

## 格式所有权与读写边界

本地存储实现管理温列块与冷湖文件。温层接收有持久确认的原始遥测、按事件时间归档的 Episodic 记录与宽对象。沿用 ADR-019 的偏移、幂等和重放契约，TTL 回收须同时满足保留期限、尚存快照和读者固定引用。Arrow 的所有者随切片生存；对齐、类型与物理表示允许时共享缓冲，压缩、转码及跨版本 Arrow 转换单独计量。段包仅作运输容器。热 KV/OSEG 继续承担事务与图访问。[物理架构](../architecture/01-Ontology-Metamodel-and-Storage.md) · [旁路语义](ADR-019-Bitemporal-Agent-Memory-and-Stream-Bridge.md)

`ontobase-runtime` 固定调用者、租户、分支代际、源 E、schema、规则指纹、推理水位、授权域与预算，经既有六插件组装执行。存储拥有 I/O 与 staging，目录拥有快照发布，调度器证明指定 E 的可恢复闭包，安全插件先裁剪事实、证明全部前提及别名路径的有效区间。CLI、MCP、Python 共享宿主命令。格式库限制在具体编解码层。可选插件方法默认返回结构化 Unsupported，原有 Builder 与公开结构体字面量保持兼容。

## 温块与自适应列裂变

1. 固定导出范围，在租户、分支代际、schema、发布范围及权限域内生成对象有效时间片。一行对应一个实体的一个不间断投影区间。保存独立 FactId、来源、策略与多值顺序口径，能从事实表回溯。对每行收集已获权、已生效的不同 PredId，按无符号 4B 大端排序形成 Characteristic Set。先按签名聚簇，再以完整谓词序列消解哈希碰撞，以实体与时间确定平局顺序。相邻小簇可装入同一块，范围和切块策略随布局版本固定。
2. 对已封块的 N 行，n 为含该谓词的行数。多值计一次，缺失计零。用整数比较 `20*n >= N`，在无溢出的域中计数。满足此条件或固定 TBox 标为核心且类型已知时晋升。仅有 schema 定义而该块全缺的核心列可全空。不同有效片、块或 schema 单独计量。保留缺失、显式空值、空集及多值基数的差异。违反已声明类型或精度的行在发布前返回带位置的错误。
3. 升列与尾列共享由 schema 绑定的稳定字段注册表。用 PredId 定位字段，不以名称重命名或块内列序号复用 Iceberg field ID。重复值按 schema 表示为列表。长尾收进 `_variant_overflow`，外部 Parquet 使用规范的 VARIANT 注解与 metadata/value 编码，字段键对 PredId 有确定的无歧义映射。采用标准 shredding 时按规范映射 typed_value 并验证可无损合并；禁止同一逻辑路径同时以两个有值表示出现。对块级晋升不发起逐块 Iceberg DDL，表使用同一次发布的稳定字段超集，缺席列按表 schema 投影。两块连续发生晋升和退回时，逻辑读值一致。[Variant 编码](https://github.com/apache/parquet-format/blob/master/VariantEncoding.md) · [Parquet shredding](https://github.com/apache/parquet-format/blob/master/VariantShredding.md)
4. 字段 Bloom 按发布范围、snapshot、数据文件、行组/块、字段 ID 或稳定 Variant 路径及规范类型编码建索引。Puffin 文件使用标准容器；自定义 blob 名称带项目命名空间和版本，footer 记录字段、snapshot-id、sequence-number 及负载版本，索引内绑定数据文件摘要、哈希/种子和位参数。阴性才可跳过范围，阳性须回表。可选索引不认识或验证失败时禁用裁剪，强依赖对象验证失败须中止导入/发布。索引命中、统计和 footer 与数据拥有同一授权范围。标准读者可忽略这些 blob 并取得相同结果。[Puffin 规范](https://iceberg.apache.org/puffin-spec/)

## 冷湖发布与外部读者

`TBox.core_predicates` 用稳定的 PredId 显式声明核心属性，既有 schema 的默认集合为空。可见行上的有类型谓词按所在块的实际覆盖率判定。对于全域没有可见值的核心属性，只有独立的 `SecurityEvaluator::disclose_lake_core_schema` 授权才允许披露字段。该能力默认为关闭；发布的域指纹包含 schema 披露权限。已签发的文件句柄在读取时重新检查当前权限和分支代际。

| 工件 | 逻辑内容和读者契约 |
| --- | --- |
| `objects_shredded` | 实体标识、租户/分支代际、schema、源 E、半开有效片、核心列和 Variant 尾列。目录保留字段映射及有符号/无符号、定尺度 Decimal、时间单位、NULL 的无损逻辑映射。 |
| `facts_stated` | 原始 FactId、FactKind、S/P/O、提交及有效区间、命名空间、策略引用、TrustTier 和分值。不同有效片与多值保留身份。 |
| `facts_inferred` | 同一源 E 和规则集下已发布的闭包与获权支撑引用，保留独立证明及精确区间。读者可区分显式与推导事实，外部授权导出仅含可交付的证明与列。 |
| 对齐视图与统计 | 发布物携带三表固定快照与字段字典、闭包视图 SQL/关系定义、按表登记的 Puffin 统计工件。SQL 按指定版本合并事实；标准读者还可直接查询三个物理表。 |

跨引擎映射固定为：EntityId、ConceptId 和 FactId 用 Iceberg `fixed[8]` 保留大端无符号身份，谓词键用 `fixed[4]`，多态对象记录显式类型标签和相应有类型的值。用 `long` 保存有符号业务时间纳秒，独立可空结束列表示开放右界。采用 `decimal(38,S)` 保留定尺度数值；缺失、Variant null、空文本、空列表分别测试。上层 SQL 可提供无损可读投影。保留 Iceberg 自身的 row lineage、field ID、sequence number 与 snapshot-id 命名空间，OntoBase 的实体身份和源 E 各有独立列。

写方先固定 E 并等待其推导完成，生成各表的标准 Parquet 数据和 v3 表 metadata JSON、Avro manifest list 与 manifests，关闭写者、验证对象和各表引用。权威发布记录固定三组 `(table UUID, immutable metadata URI, snapshot-id)`、表/视图 schema、规则指纹、源 E、授权域、侧车摘要和对象根。现有 `LakeSnapshots { objects, stated_facts, inferred_facts }` 保持三个 u64。用同一次目录 CAS 将 `SemanticSnapshot.lake` 与完整发布记录绑定到租户、分支代际和指定语义快照，校验 expected generation/head/schema 及原发布版本；同 E 重导出也不能覆盖别人已发布的条目。先后独立完成的三次表提交不能让读者看到混搭。读者固定目录根并按记录显式选 snapshot，旧根、旧数据与读引用一起保留。外部标准读者取得同一发布记录，逐表固定版本。崩溃留下的无主文件在宽限期后按可达性回收。[Iceberg 规范](https://iceberg.apache.org/spec/) · [现有快照接口](../../crates/ontobase-traits/src/catalog.rs)

普通导出物仅含目标授权域获权的数据、证明和统计，按历史权限边界切片。独立标准读者通常拥有文件级访问能力，发布目录与交付凭证须先按授权域隔离。交付的静态副本记录授权时点；要求在线即时撤权的场景通过受控读服务访问。全量可恢复段包属于单独备份权限。低权对照检查数据、元数据、Bloom、清单计数、诊断及解释均无隐藏诱饵。跨租户 URI、未绑定快照或未完成的发布均拒绝读取。

独立核验使用与产品无链接关系的标准 Iceberg 读者，实际打开 v3 元数据、manifest 链及指定三表 snapshot，同时以第二个独立的 Parquet/Variant 读实现复核逻辑值。记录读者精确版本、扩展与文件摘要，以手工生成/独立计算的有类型行、区间、支持集合为真值。只读 footer、以 Arrow struct 展开未知 Variant、仅回读本产品输出中常规标量三项均无法证明 v3 Variant 互操作。按第 23 周 fixtures 先核对外部读者能力，失败保留文件、输入和原始诊断。[专项契约](../validation/phase1/sprint12/acceptance-contract.md)

## 全量段包与新实例恢复

沿用 `StorageBackend::{export_bundle,read_bundle_chunk,stage_bundle_chunk,import_bundle}`、`BundleLimits`、`OntoBase/bundle-root/1` 和 BLAKE3-256 内容寻址。导出受信宿主固定一个可恢复快照、保留历史下界、段 checkpoint 与规则指纹。清单认证每个对象的显式类型标记、长度、摘要、子引用、段 ID 及节点数。已有根和旧对象的字节编码保持不变；新能力需要版本可识别的描述对象或新 envelope 与 reader 门禁，未知必需类型拒绝。清单与对象同时受字节、对象、块大小及递归图遍历预算约束。[段包契约](../../crates/ontobase-traits/src/bundle.rs)

完整包覆盖未 flush 的 L0 差分和双时态事实、OSEG、映射与词典表版本、PropsRef、模式/规则及版本历史、证明与恢复水位、记忆/桥接 checkpoint 与幂等回执，以及声称随包可恢复的温冷数据和三表快照。分区位点须绑定来源身份。外部原始旁路按可移植性声明内含对象或受信宿主预配的带摘要引用，后者须在发布前验证；独立空实例全量验收使用自包含包。认证凭证、当前租约和进程内能力由目标重新颁发。全量对拍时保留源租户、历史提交/FactId/SegmentId 与既有 OSEG 文件字节。

接收方在私有 staging 分块校验偏移、长度、摘要，验证根内容、完整的有类型无环引用闭包、字典及跨段目标、恢复水位与 schema，拒绝缺失必需引用和非规范路径。仅在当前权限、租约和目标 generation/head/schema CAS 均成立时，用一次原子发布切换可见根并写入幂等回执。重试先重新鉴权，同键同根同参数返回原回执，同键异参或不同目标身份报冲突。发布点之前取消或掉电则目标旧视图继续可读；发布后应答丢失可恢复原回执。验证包括没有原始数据或索引缓存的空实例重新开库，并在源 E 和至少一个旧 E 上按两种权限逐项比较 PGQ/GQL、证明、PPR/PCST、向量/全文、记忆与桥接恢复。固定权重、并列次序与预算，保留实际差异清单。

## 对外接口与分期

| 操作族 | CLI、Python 与 MCP 入口 |
| --- | --- |
| 抽取、语法、审批 | CLI/Python 提供语法、受限抽取、待审状态；MCP 保留 grammar resource 与四原语。抽取和受管变更以绑定上下文的版本化动作调用，宿主持有权限、证据与污点。恢复审批使用受信宿主授权，票号只供定位。 |
| 多模型检索、记忆、遥测 | ground/expand 请求绑定模型槽、时刻、预算与授权证据；通过同一宿主支持记忆写入/巩固/读取、遥测分区提交与回执读取。CLI/Python 使用有类型的请求，MCP 通过能力发现、schema 绑定的动作与资源呈现等价操作。受管谓词写仍走原子替代。 |
| 湖与段包 | CLI 提供 `export-lake`、`inspect-lake`、`lake-files`、`export-bundle` 和 `import-bundle`；Python 提供同语义同步和取消可传递的异步入口。MCP 使用宿主签发且绑定作用域的 artifact handle，受权管理动作在 `onto_invoke_action` 中经风险、票据与 CAS 门禁，读路径返回获权清单/状态；stdio 与 Streamable HTTP 均由服务器选择实际目录，客户端参数不能指定主机路径或写租约。 |
| 构建与协议验收 | 复跑旧四原语与旧插件，快照、幂等、错误类别与字段一致。同步 Python 释放 GIL，异步取消以持久发布点区分零发布与原回执。Windows x64 和 manylinux_2_28 x86_64 均以 `cp310-abi3` wheel 验证常规 CPython 3.11–3.15；无 Python 的 Rust workspace 独立构建测试。 |

v0.1 已支持的固定路径 PGQ `GRAPH_TABLE`、GQL `MATCH … RETURN`、参数与结构化诊断全部复跑。v0.2 增加有显式常量界的单谓词定向重复路径 `*m..n`，要求调用者可见的绑定锚点与 `0 ≤ m ≤ n ≤ 8`。首版承诺可达端点集合，按可见路径的共同有效切片求交/并，零跳仅含获权可见起点；每跳执行授权，预算同时限制工作量、深度、内存、超时、中间结果。保持外层已有查询的行语义。无上界/动态上界、完整路径枚举、最短路径、OPTIONAL MATCH、写入语法及任意 SQL 扩展留待后续单独评审，原始位置返回 UnsupportedFeature 或有位置的范围错误。方言矩阵与真实 CLI、MCP、wheel 的输入输出作为交付证据。[v0.1 语法实测](../validation/sprint8/week15/pgq-gql.txt)

## 交付门禁

第 23 周先审依赖路线、独立读者样例及三表发布，在新工作树验证基线门禁后才接入温块与表导出。第 24 周做段包恢复、跨入口集成、六插件替换和故障演练。第二次评审以本地 DCO 提交、五项门禁、探针批准组合、逐例外部读取差异为零、全新实例无损恢复、双栈协议回归及双平台 Rust 1.90.0 与严格依赖审计为证。另一次 RC 签发审查覆盖 Sprint 9–12 合并基线、统一基准与 Quickstart、公开双语文档、CHANGELOG、双平台单二进制与 CPython 3.11–3.15 安装矩阵、SBOM/第三方声明、SHA-256、可安装候选和可重放日志。签发版本、标签、推送及发布按最终批准执行。

### 本地表快照与移植

版本化 TBox 的 `core_predicates` 以 PredId 集合声明需要强列的谓词，省略时集合为空，未知 ID 由 schema 发布拒绝。其余有类型谓词按各块 5% 覆盖率判定。授权域内出现过的核心谓词可在其他块生成全空列。独立的 `disclose_lake_core_schema` 许可允许发布整域全缺失的核心声明，默认关闭。 schema 许可加入冻结权限域指纹，失去当前权限后，历史目录与已打开的传输句柄均拒绝读回。

每个源提交 E 由同一次 Fjall 持久批更新既有 manifest 的三表引用和该授权域的收据。源事务日志及推理水位沿用既有记录。三表 snapshot ID 从 E 和表序号确定，UUID 另绑定租户、分支代际、调用者及冻结策略域。公开文件只从完成该 E 水位的获权 Stated 行与独立获权 L2 证明构造，获权时间端点分割授权证明历史。外部文件是按权限冻结的副本。分支 fork 在自己的权限域重新生成导出物。

本地 Iceberg 表采用不可变文件和全量可见行替代快照。每个新快照重新分配其插入行的 Iceberg row ID，项目 FactId 与实体 ID 保持稳定。表级根记录完整快照历史、原始纳秒及独立证明。按域维护字段注册表，强列使用稳定的顶层 ID，列表 element 使用相邻保留 ID。Puffin blob 按表 UUID、snapshot ID、sequence、field ID 和权限域绑定，长尾子字段额外绑定 PredId 与规范路径。

归档中的标准表 metadata 与 Avro 引用以固定逻辑 URI 写入。安装时先验证完整内容地址，再在目标存储根生成具有本机绝对 file URI 的标准目录，使 Apache Iceberg 无需 URI 拦截器即可加载。表数据与 Puffin 在两种目录中字节相同。发布前完成不可变目录持久化；进程中断仅可能留下未引用对象。对外公开的发布回执包含作用域内的源版本、快照号和内容地址。
