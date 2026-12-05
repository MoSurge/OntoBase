use parquet::basic::{LogicalType, Repetition, Type as PhysicalType};
use parquet::column::reader::get_typed_column_reader;
use parquet::data_type::{ByteArray, ByteArrayType};
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::file::writer::SerializedFileWriter;
use parquet::schema::types::Type;
use parquet_variant::{Variant, VariantBuilder};
use std::fs::File;
use std::sync::Arc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = std::env::args_os().nth(1).ok_or("supply output.parquet")?;
    let leaves = ["metadata", "value"]
        .into_iter()
        .map(|name| {
            Type::primitive_type_builder(name, PhysicalType::BYTE_ARRAY)
                .with_repetition(Repetition::REQUIRED)
                .build()
                .map(Arc::new)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let annotation = LogicalType::Variant { specification_version: Some(1) };
    let overflow = Type::group_type_builder("_variant_overflow")
        .with_id(Some(10))
        .with_repetition(Repetition::REQUIRED)
        .with_logical_type(Some(annotation.clone()))
        .with_fields(leaves)
        .build()?;
    let schema = Type::group_type_builder("objects_shredded")
        .with_fields(vec![Arc::new(overflow)])
        .build()?;
    let values = [
        VariantBuilder::new().with_value("lake").finish(),
        VariantBuilder::new().with_value(-42_i64).finish(),
        VariantBuilder::new().with_value(Variant::Null).finish(),
    ];
    let mut file = SerializedFileWriter::new(File::create(&output)?, Arc::new(schema), Default::default())?;
    let mut group = file.next_row_group()?;
    for i in 0..2 {
        let mut column = group.next_column()?.ok_or("missing column")?;
        let data: Vec<_> = values.iter().map(|(metadata, value)| {
            ByteArray::from(if i == 0 { metadata.as_slice() } else { value.as_slice() })
        }).collect();
        column.typed::<ByteArrayType>().write_batch(&data, None, None)?;
        column.close()?;
    }
    group.close()?;
    file.close()?;
    let file = SerializedFileReader::new(File::open(&output)?)?;
    let root = file.metadata().file_metadata().schema_descr().root_schema();
    assert_eq!(root.get_fields()[0].get_basic_info().logical_type_ref(), Some(&annotation));
    let group = file.get_row_group(0)?;
    let mut columns = [Vec::new(), Vec::new()];
    for (i, column) in columns.iter_mut().enumerate() {
        let mut reader = get_typed_column_reader::<ByteArrayType>(group.get_column_reader(i)?);
        assert_eq!(reader.read_records(3, None, None, column)?, (3, 3, 3));
    }
    for (i, expected) in [Variant::from("lake"), Variant::Int64(-42), Variant::Null].into_iter().enumerate() {
        assert_eq!(Variant::try_new(columns[0][i].data(), columns[1][i].data())?, expected);
    }
    println!("rows=3 parquet_field_id=10 logical_type=VARIANT(1) roundtrip=string,i64,variant-null");
    Ok(())
}
