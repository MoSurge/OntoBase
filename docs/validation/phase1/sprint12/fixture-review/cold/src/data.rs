use super::{Result, new_file};
use parquet::basic::{LogicalType, Repetition, Type as Physical};
use parquet::column::reader::get_typed_column_reader;
use parquet::data_type::{ByteArray, ByteArrayType, Int64Type};
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::file::writer::SerializedFileWriter;
use parquet::schema::types::Type;
use parquet_variant::{Variant, VariantBuilder};
use serde_json::{Value, json};
use std::fs::File;
use std::path::Path;
use std::sync::Arc;

fn annotation() -> LogicalType {
    LogicalType::Variant {
        specification_version: Some(1),
    }
}

pub fn write(path: &Path, rows: &[(i64, Variant<'_, '_>)]) -> Result<()> {
    let id = Type::primitive_type_builder("entity_id", Physical::INT64)
        .with_repetition(Repetition::REQUIRED)
        .with_id(Some(1))
        .build()?;
    let leaves = ["metadata", "value"]
        .into_iter()
        .map(|name| {
            Type::primitive_type_builder(name, Physical::BYTE_ARRAY)
                .with_repetition(Repetition::REQUIRED)
                .build()
                .map(Arc::new)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let overflow = Type::group_type_builder("_variant_overflow")
        .with_repetition(Repetition::REQUIRED)
        .with_id(Some(10))
        .with_logical_type(Some(annotation()))
        .with_fields(leaves)
        .build()?;
    let schema = Type::group_type_builder("objects")
        .with_fields(vec![Arc::new(id), Arc::new(overflow)])
        .build()?;
    let mut w = SerializedFileWriter::new(new_file(path)?, Arc::new(schema), Default::default())?;
    let mut group = w.next_row_group()?;
    let mut column = group.next_column()?.ok_or("missing id column")?;
    let ids = rows.iter().map(|(id, _)| *id).collect::<Vec<_>>();
    column.typed::<Int64Type>().write_batch(&ids, None, None)?;
    column.close()?;
    let variants = rows
        .iter()
        .map(|(_, v)| VariantBuilder::new().with_value(v.clone()).finish())
        .collect::<Vec<_>>();
    for i in 0..2 {
        let mut c = group.next_column()?.ok_or("missing variant column")?;
        let parts = variants
            .iter()
            .map(|(m, v)| ByteArray::from(if i == 0 { m.as_slice() } else { v.as_slice() }))
            .collect::<Vec<_>>();
        c.typed::<ByteArrayType>().write_batch(&parts, None, None)?;
        c.close()?;
    }
    group.close()?;
    w.close()?;
    Ok(())
}

pub fn read(path: &Path) -> Result<Vec<(i64, Value)>> {
    let file = SerializedFileReader::new(File::open(path)?)?;
    let top = file
        .metadata()
        .file_metadata()
        .schema_descr()
        .root_schema()
        .get_fields();
    assert_eq!(top.len(), 2); // row lineage is entirely inherited from manifests
    assert_eq!(top[0].get_basic_info().id(), 1);
    let info = top[1].get_basic_info();
    assert_eq!(info.id(), 10);
    assert_eq!(info.logical_type_ref(), Some(&annotation()));
    let group = file.get_row_group(0)?;
    let n = usize::try_from(group.metadata().num_rows())?;
    let mut ids = Vec::new();
    let mut id_reader = get_typed_column_reader::<Int64Type>(group.get_column_reader(0)?);
    assert_eq!(id_reader.read_records(n, None, None, &mut ids)?, (n, n, n));
    let mut parts = [Vec::new(), Vec::new()];
    for (i, part) in parts.iter_mut().enumerate() {
        let mut r = get_typed_column_reader::<ByteArrayType>(group.get_column_reader(i + 1)?);
        assert_eq!(r.read_records(n, None, None, part)?, (n, n, n));
    }
    ids.into_iter()
        .enumerate()
        .map(|(i, id)| {
            let v = match Variant::try_new(parts[0][i].data(), parts[1][i].data())? {
                Variant::Null => Value::Null,
                Variant::BooleanTrue => json!(true),
                Variant::Int64(x) => json!(x),
                s if s.as_string().is_some() => json!(s.as_string()),
                _ => return Err("unexpected variant value".into()),
            };
            Ok((id, v))
        })
        .collect()
}
