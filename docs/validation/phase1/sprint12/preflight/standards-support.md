# 格式互读正对照与 iceberg 0.8.0 的能力边界

**结论。** DuckDB 1.5.3 在独立进程中读出了 Rust 探针写入的三个真实 Parquet Variant 值。Apache `iceberg 0.8.0` 的源码包含 v3 表元数据和 manifest 写出分支，但其表 schema 类型系统没有 `variant`。因此，即使解除依赖冲突，直接交由该版本创建含 `_variant_overflow: variant` 的完整冷表仍有功能缺口。本次没有从已发布的 Iceberg 三表快照读到这三个值。

## 1. 独立进程读取 Rust 生成的 Parquet

Windows x64，CPython 3.13，公开发行的 `duckdb==1.5.3` wheel 单独安装到探针目录，无其他 Python 依赖。以 `python -I -S` 启动，内存连接关闭自动安装、自动加载及未签名扩展，仅加载该 wheel。输入是 Windows 隔离探针所写的原始 527 字节文件。通过 DuckDB 自带的 Parquet/Variant 实现取类型、数值与字段 ID。所有断言通过，退出码 0。[固定 Parquet 样本](fixtures/rust-variant.parquet) · [生成程序](parquet_io.rs) · [DuckDB Variant 文档](https://duckdb.org/docs/stable/sql/data_types/variant) · [DuckDB 1.5.3](https://pypi.org/project/duckdb/1.5.3/)

| 检查 | 实测 |
| --- | --- |
| Parquet SHA-256 | `73c3660a20d73c20c4f4215d1a55f6b91048e68a8546d4f95e3e5ece4ad20149` |
| 3 个行值 | 列类型均为 `VARIANT`。依次为 `VARCHAR lake`、`INT64 -42`、`VARIANT_NULL`。 |
| 字段身份 | `_variant_overflow` 的 field ID 为 10；`metadata` 和 `value` 两个子字段无 ID。 |

## 2. 读取 Apache 已发布的元数据及 Puffin 文件

输入来自 crates.io 的 `iceberg-0.8.0` 源码归档，`.cargo_vcs_info.json` 指向 Apache 提交 `7f2dda3a3807e89b162785b4f16d655ca6b84f79`。Python 标准库核对元数据及 Puffin 封装和两个完整载荷的摘要。[官方 v3 样例](https://github.com/apache/iceberg-rust/blob/7f2dda3a3807e89b162785b4f16d655ca6b84f79/crates/iceberg/testdata/table_metadata/TableMetadataV3ValidMinimal.json) · [官方 Java 生成的 Puffin 样例](https://github.com/apache/iceberg-rust/tree/7f2dda3a3807e89b162785b4f16d655ca6b84f79/crates/iceberg/testdata/puffin/java-generated) · [Puffin 规范](https://iceberg.apache.org/puffin-spec/)

| 文件 | 字节／SHA-256 | 实测 |
| --- | --- | --- |
| `TableMetadataV3ValidMinimal.json` | 1,483／`39fd66b7d75faeb9ba75eda907a10f8b8b224ccfed37d312a88254eb898811d7` | format-version 3，next-row-id 0，三个 long 字段，零快照。此夹具没有 Variant 数据。 |
| `sample-metric-data-uncompressed.bin` | 355／`23bd3eab427835f39c769867952699bbde99a6589081c52c670704801af0bea9` | 三处 magic 均为 `PFA1`，footer 载荷 243 B，无压缩。两个 blob 的 (fields, snapshot ID, sequence number, offset, length) 依次为 ([1],2,1,4,9)、([2],2,1,13,83)，与 Apache 夹具预期一致。 |

在本文件所在目录，将下面的验证程序保存为 `standards_check.py`，将对应的 crates.io 源码归档解压至 `iceberg-0.8.0`。运行 `python -m pip install --no-deps --only-binary=:all: --target reader duckdb==1.5.3` 和 `python -I -S standards_check.py reader fixtures/rust-variant.parquet iceberg-0.8.0`。全程无需 OntoBase 服务。[官方 crate 源码归档](https://static.crates.io/crates/iceberg/iceberg-0.8.0.crate)

```python
import hashlib
import json
from pathlib import Path
import sys

reader, parquet, src = map(Path, sys.argv[1:])
sys.path.insert(0, str(reader.resolve()))
import duckdb

sha = lambda raw: hashlib.sha256(raw).hexdigest()
assert duckdb.__version__ == "1.5.3"
assert sha(parquet.read_bytes()) == "73c3660a20d73c20c4f4215d1a55f6b91048e68a8546d4f95e3e5ece4ad20149"
db = duckdb.connect(config={"autoinstall_known_extensions": "false",
                            "autoload_known_extensions": "false",
                            "allow_unsigned_extensions": "false"})
sql = """SELECT typeof(_variant_overflow), variant_typeof(_variant_overflow),
                _variant_overflow::VARCHAR FROM read_parquet(?)"""
rows = db.execute(sql, [str(parquet)]).fetchall()
assert rows == [("VARIANT", "VARCHAR", "lake"), ("VARIANT", "INT64", "-42"),
                ("VARIANT", "VARIANT_NULL", None)]
fields = db.execute("SELECT name, field_id FROM parquet_schema(?)", [str(parquet)]).fetchall()
assert fields == [("objects_shredded", None), ("_variant_overflow", 10),
                  ("metadata", None), ("value", None)]
data = src / "testdata"
raw = (data / "table_metadata/TableMetadataV3ValidMinimal.json").read_bytes()
assert sha(raw) == "39fd66b7d75faeb9ba75eda907a10f8b8b224ccfed37d312a88254eb898811d7"
table = json.loads(raw)
assert (table["format-version"], table["next-row-id"], table.get("snapshots", [])) == (3, 0, [])
assert [f["type"] for f in table["schemas"][0]["fields"]] == ["long"] * 3
b = (data / "puffin/java-generated/sample-metric-data-uncompressed.bin").read_bytes()
assert sha(b) == "23bd3eab427835f39c769867952699bbde99a6589081c52c670704801af0bea9"
size = int.from_bytes(b[-12:-8], "little")
start = len(b) - 12 - size
assert size == 243 and b[:4] == b[-4:] == b[start-4:start] == b"PFA1" and b[-8:-4] == bytes(4)
blobs = json.loads(b[start:-12])["blobs"]
actual = []
for v in blobs:
    i, n = v["offset"], v["length"]
    assert 4 <= i < i + n <= start - 4
    actual.append((v["fields"], v["snapshot-id"], v["sequence-number"],
                   i, n, sha(b[i:i+n])))
assert actual == [
    ([1], 2, 1, 4, 9, "19cc02f26df43cc571bc9ed7b0c4d29224a3ec229529221725ef76d021c8326f"),
    ([2], 2, 1, 13, 83, "21d8e8857f89204093ece4ed7d99338aa719a00e2181c2925ef2fefaa57f463e"),
]
print("DuckDB Variant rows=3 field_id=10 | Iceberg JSON v3 schemas=1 snapshots=0 | Puffin blobs=2")
```

## 3. 固定版本源码复核

| 能力 | `iceberg 0.8.0` 证据与判读 |
| --- | --- |
| 表 schema 表达能力 | `Type` 仅有 Primitive、Struct、List、Map，闭合的 `PrimitiveType` 没有 Variant。反序列化只对 decimal/fixed 特判，其他名字交给此枚举。无法构造标准表字段 `"type":"variant"`。将其声明为 struct 或 binary 会改变表语义。[Type](https://github.com/apache/iceberg-rust/blob/7f2dda3a3807e89b162785b4f16d655ca6b84f79/crates/iceberg/src/spec/datatypes.rs#L84-L93) · [PrimitiveType](https://github.com/apache/iceberg-rust/blob/7f2dda3a3807e89b162785b4f16d655ca6b84f79/crates/iceberg/src/spec/datatypes.rs#L210-L250) · [Serde](https://github.com/apache/iceberg-rust/blob/7f2dda3a3807e89b162785b4f16d655ca6b84f79/crates/iceberg/src/spec/datatypes.rs#L285-L307) |
| 写出路径 | `TableMetadataEnum::V3` 有序列化分支；有 v3 data/delete manifest builder 及 manifest list writer，源内含 v3 manifest list 往返测试。读源码确认 API 存在，本对照没有运行该包的完整建表、追加、提交或行血缘测试。[TableMetadata](https://github.com/apache/iceberg-rust/blob/7f2dda3a3807e89b162785b4f16d655ca6b84f79/crates/iceberg/src/spec/table_metadata.rs#L873-L877) · [manifest writer](https://github.com/apache/iceberg-rust/blob/7f2dda3a3807e89b162785b4f16d655ca6b84f79/crates/iceberg/src/spec/manifest/writer.rs#L121-L149) · [manifest list 测试](https://github.com/apache/iceberg-rust/blob/7f2dda3a3807e89b162785b4f16d655ca6b84f79/crates/iceberg/src/spec/manifest_list.rs#L1757) |
| Puffin | 上游 reader 包含 Java 生成的无压缩／Zstd blob 测试，writer 包含空无压缩文件与 Java 逐字节比较测试。本机独立读取的是有两个 blob 的无压缩样例。[reader tests](https://github.com/apache/iceberg-rust/blob/7f2dda3a3807e89b162785b4f16d655ca6b84f79/crates/iceberg/src/puffin/reader.rs#L77-L105) · [writer test](https://github.com/apache/iceberg-rust/blob/7f2dda3a3807e89b162785b4f16d655ca6b84f79/crates/iceberg/src/puffin/writer.rs#L293) |

第二次评审仍须从独立表读者经 v3 metadata → Avro manifest list → manifest → Parquet 读到真实 Variant，核对两代以上有数据快照、行血缘、删除/替换与对齐视图。公开读者可忽略自有 Bloom blob；其查询仍须与精确结果一致。构建/审计探针、文件级正对照和表级验收的证据分别归档。
