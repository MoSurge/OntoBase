# 冷湖三表与授权文件交付

在仓库根目录用 Rust 1.90.0、Python 3.11+、JDK 21 运行以下命令。`--tools` 接受已缓存的上游 JAR 目录，`--jdk` 可指定本地 JDK，省略时选择缓存中的 JDK 或 `JAVA_HOME`。驱动在启动前逐包核验 SHA-256，并为每次测试新建数据库、表目录和 JVM 类目录。[上游 JAR、版本与摘要](../../fixture-review/table-reader/jars.json)

```sh
python docs/validation/phase1/sprint12/implementation/cold/run.py --profile release --output target/s12-cold
```

| Windows x64 Release 验收项 | 输入与断言 | 原始记录 |
| --- | --- | --- |
| 发布与故障恢复 | 4 个并发发布者得到同一回执。分别在三表之间、CAS 前、持久化后应答前终止子进程并重开。可选侧车读失败回退获权扫描，已声明文件损坏拒绝验真。 | [存储与故障点](windows/storage.log) |
| 字段 Bloom | 1,000 个成员逐一探测，假阴性 0。10,000 个未出现的值中误报 6 个。 | [Bloom 分子与分母](windows/storage.log) |
| 声明侧车错绑 | 分别只替换标准 Puffin footer 内的 snapshot ID、表 UUID、授权域，再单独损坏结尾 magic。真实 CLI 对四例全部拒绝，逐例恢复原字节后四次返回原回执。 | [四项负例与退出码](windows/puffin-scopes.log) |
| 核心与覆盖率 | 低权域与独立 schema 授权域各导出 100 个对象、110 行可见事实。外部 Java 共验证 8 个 4% 尾列值、10 个 5% 强列值、2 个稀疏核心值；仅 schema 域披露的两个核心声明共 200 个空单元格，隐藏值 0。 | [运行时发布](windows/core-promotion.log) · [独立写者](windows/external-core-writer.log) · [Iceberg Java 逐行校验](windows/core-iceberg.log) |
| 公开域双库对拍 | 两个数据库仅在隐蔽证明与事实方面不同。运行时逐代对比 3 对公开域归档，核验 schema、字段、数据与 Puffin。在含秘密数据的库中，同一 E 额外发布一次特权域，检查特权根与公开根不同、公开域回执仍可读。另验旧代句柄和现期撤权。 | [运行时](windows/runtime.log) |
| 标准表与文件读回 | Apache Iceberg Java 1.12.0 在同一个获权目录执行 3 表 × 3 代 × 2 种 Puffin 模式 = 18 次显式快照扫描，核对 40 行、16 条可见证明和 107 个侧车描述，忽略 3 个未登记的 Parquet 文件。Parquet 读者另解码 9 个数据文件共 20 行。按三个绑定目录执行对应 SQL 的两个快照扫描，检查 3 代共 14 行的对齐闭包。 | [Java 表与文件读回](windows/iceberg.log) · [文件摘要](windows/inputs.json) |
| 段包搬迁 | 全新实例还原，在源库删除并重启目标库后重新读取三代。另扣留一个已声明文件验证零发布。独立 JVM 从目标目录重新执行同一表级与文件级真值。 | [还原](windows/bundle-lake.log) · [搬迁后 Java 读回](windows/restored-iceberg.log) |
| 限域交付 | 仅授 `lake-export` 的主体在三代均被拒绝全量备份。运行时拒绝 3 个失效代际的发布请求，并验证文件句柄越域拒读、摘要匹配和关闭后拒读。独立 JVM 在源库删除后执行 3 表 × 3 代 = 9 次表扫描，共读回 12 行，越权行 0。 | [权限与交付](windows/lake-delivery.log) · [独立读回](windows/delivered-iceberg.log) |

驱动以独立真值断言可见半开区间、对象真实类型、获权证明叶、推导规则结果、行身份和变更序号。它由单独 JVM 调用 `StaticTableOperations`、`TableScan.useSnapshot`、`IcebergGenerics`、`Puffin.read` 与 Parquet 原生读者。对齐检查读取生成的目录绑定与固定 SQL，在表级快照上执行两个分支的 `UNION ALL` 并对拍原始事实和推导的并集。此项覆盖已冻结的对齐视图语法。各子进程的命令、耗时与退出码随日志归档。[读者与真值](ReadLake.java) · [限域文件读者](ReadDelivery.java) · [JDK](windows/java-version.log)

另起的官方写者正对照用 Iceberg Java 1.12.0 通过内存 catalog 与内存 FileIO 写入两代无压缩 Parquet，每代追加一条有符号整数 Variant。按两次显式 snapshot ID 共读回 3 行，并断言两个真实值与行血缘。字段晋升的外部数据集由独立 Cargo 工作区通过公开 SDK 生成，两个获权目录分别由 Java 表级读者读取 3 张表，共 6 次扫描。这组分母独立于主面板的 18 次扫描。[外部 SDK 写者](MakePromotion.rs) · [逐行真值](ReadPromotion.java)

同一 SDK 交付目录中的两份 Vortex 温块分别包含 100 行，官方 Vortex 0.69.0 独立进程逐行核对类型、实体、有效区间、强列与溢出值。普通域为 3 个强列，持有独立 schema 授权的域为 5 个强列，其中 2 列全空。复跑时在上述命令末尾追加 `--official-warm-reader <已编译的官方验证程序>`。统一套件设置 `ONTOBASE_VORTEX_READER_TARGET` 时直接复用该目标目录中的官方读者。Windows Hadoop 使用 JAR 内的纯 Java 本地文件读取，日志保留缺少可选 winutils/native-hadoop 的原始提示。[Vortex 逐域分母与退出码](windows/core-vortex.log) · [官方验证程序](../warm/reader/src/main.rs)
