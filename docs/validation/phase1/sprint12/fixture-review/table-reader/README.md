# 独立 Apache Iceberg v3 表级互读

**通过。** Windows MSVC 写者、Linux x86_64 glibc 2.28 写者各自产出完整的两代表。将 Linux 表逐文件取回后，在 Windows x64 上用同一个独立 Java 读者分别执行两组扫描。每组 5 次，总计 10 次。两组的 Variant 类型和值、行 ID、最近更新序号、历史可见行、选中的数据文件及忽略可选侧车后的行集均与独立真值一致。[Windows 写者原始输出](windows-writer.log) · [Linux 写者原始输出](linux-writer.log)

读者固定为 Apache Iceberg Java 1.12.0，提交 `212aa894e919ff9fdf89160da4aadcbe6858ac01`，以官方 Spark 4.1 / Scala 2.13 runtime JAR 分发。测试直接调用该 JAR 内的官方 `StaticTableOperations`、`TableScan.planFiles`、`IcebergGenerics.read(table).useSnapshot(id)`、`Puffin.read`。JVM 类路径只含测试驱动及 6 个有 SHA-256 的公开 JAR，无 OntoBase、Spark 服务或外部目录。JDK 为 Microsoft OpenJDK 21.0.9+10-LTS，Windows x64 ZIP SHA-256 为 `96cda27c4d2171b94125e2c7dedad3d22c8e02f99babfe3369ac52af06b4397a`。Hadoop 3.4.1 报告未安装 winutils/native-hadoop，使用内置 Java 本地文件读取，两组主程序均以 0 退出。[依赖包地址和指纹](jars.json) · [Apache Iceberg 发行版](https://iceberg.apache.org/releases/) · [官方表扫描接口源码](https://github.com/apache/iceberg/blob/212aa894e919ff9fdf89160da4aadcbe6858ac01/data/src/main/java/org/apache/iceberg/data/IcebergGenerics.java)

## 逐行真值与反例

从第二代 metadata 各自固定快照。通过 Iceberg 的行血缘投影读取两个隐藏字段，保留 Variant null 的类型。追加的 Parquet 数据只含实体和 Variant 业务列。驱动按实体键排序后逐字段断言原生 Java 类型和值，行身份直接取自标准读者。再用第一代 metadata 复读 101 并断言该代找不到 202。[读者与独立真值](ReadFixture.java)

| 显式 snapshot-id | 实体 | Iceberg Variant 物理类型与实值 | `_row_id` | `_last_updated_sequence_number` |
| --- | ---: | --- | ---: | ---: |
| 101 和 202 | 11 | STRING · lake | 0 | 1 |
| 101 和 202 | 12 | INT64 · −42 | 1 | 1 |
| 仅 202 | 21 | NULL · Variant null | 2 | 2 |
| 仅 202 | 22 | BOOLEAN_TRUE · true | 3 | 2 |

两份文件清单均包含 `data/unlisted.parquet` 诱饵。读者对 101 仅规划 `101.parquet`，对 202 仅规划 `101.parquet` 和 `202.parquet`。驱动先通过官方 Puffin 读者打开已登记的自定义 blob，核对类型、字段 10、快照 202、序号 2 与完整载荷。随后在同一份二代元数据上分别允许和禁止打开任何 Puffin 文件，以全新 Table 和 FileIO 重做两次快照查询。数据扫描期间两组均打开 0 个侧车。跨平台数据 Parquet、诱饵和 Puffin 内容相同，metadata 与 Avro 清单含各输入实例的显式绝对位置，证据独立记录每个文件的长度和 SHA-256。[Windows 输入清单](windows-inputs.json) · [Linux 输入清单](linux-inputs.json)

## 复跑

在仓库根目录使用 Python 3.11+ 和 JDK 21。先运行本轮 Rust 夹具写出一张表；生成时的 file URI 必须仍然能指向相应数据与清单。将下面的 `--jdk`、`--table` 替换为实际本地目录。首次使用 `--fetch` 下载已固定的 JAR 并校验 SHA-256，已有缓存可去掉该参数离线运行。Windows 和 Linux 均可使用同一个 [驱动脚本](run.py)。

```sh
python docs/validation/phase1/sprint12/fixture-review/table-reader/run.py --jdk path/to/jdk21 --tools target/s12-fixtures/table-reader --table target/s12-fixtures/warehouse/demo/objects --fetch --log target/s12-fixtures/table-reader-repeat.log --inputs target/s12-fixtures/table-reader-inputs.json
```

每次执行为编译的测试驱动建立新的临时目录。日志包含实际 JDK、Apache Iceberg build ID、完整调用参数、标准输出/错误及各子进程退出码。最终硬断言为 `metadata-generations=2 snapshots=2 scans=5 decoy-rows=0 sidecar-opens-during-scans=0 oracle-differences=0`。
