//! Parquet fields and their Iceberg schema are built from the same typed definition.
use super::WireResult;
use crate::warm::shred::WarmValue as V;
use parquet::{
    basic::{LogicalType, Repetition, Type as P},
    data_type::*,
    file::writer::SerializedFileWriter,
    schema::types::Type,
};
use parquet_variant::{Variant, VariantBuilder, VariantDecimal16};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Kind {
    Fixed(i32),
    Long,
    Int,
    Text,
    Binary,
    Bool,
    Double,
    Decimal(u8),
    Variant,
    List(i32, Box<Kind>),
}
#[derive(Clone)]
pub(super) struct Field {
    pub id: i32,
    pub name: String,
    pub kind: Kind,
    pub required: bool,
}
impl Field {
    pub fn new(id: i32, name: &str, kind: Kind, required: bool) -> Self {
        Self {
            id,
            name: name.into(),
            kind,
            required,
        }
    }
    pub fn iceberg(&self) -> Value {
        json!({"id":self.id,"name":self.name,"required":self.required,"type":self.kind.iceberg()})
    }
}
impl Kind {
    fn iceberg(&self) -> Value {
        match self {
            Self::List(id, k) => {
                json!({"type":"list","element-id":id,"element":k.iceberg(),"element-required":true})
            }
            Self::Fixed(n) => json!(format!("fixed[{n}]")),
            Self::Decimal(s) => json!(format!("decimal(38,{s})")),
            _ => json!(match self {
                Self::Long => "long",
                Self::Int => "int",
                Self::Text => "string",
                Self::Binary => "binary",
                Self::Bool => "boolean",
                Self::Double => "double",
                Self::Variant => "variant",
                _ => return Value::Null,
            }),
        }
    }
    fn schema(&self, name: &str, id: Option<i32>, rep: Repetition) -> WireResult<Arc<Type>> {
        let fields = match self {
            Self::Variant => Some((
                LogicalType::Variant {
                    specification_version: Some(1),
                },
                ["metadata", "value"]
                    .into_iter()
                    .map(|n| Self::Binary.schema(n, None, Repetition::REQUIRED))
                    .collect::<WireResult<Vec<_>>>()?,
            )),
            Self::List(element, k) => {
                let item = k.schema("element", Some(*element), Repetition::REQUIRED)?;
                let repeated = Type::group_type_builder("list")
                    .with_repetition(Repetition::REPEATED)
                    .with_fields(vec![item])
                    .build()?;
                Some((LogicalType::List, vec![Arc::new(repeated)]))
            }
            _ => None,
        };
        if let Some((ty, fields)) = fields {
            return Ok(Arc::new(
                Type::group_type_builder(name)
                    .with_id(id)
                    .with_repetition(rep)
                    .with_fields(fields)
                    .with_logical_type(Some(ty))
                    .build()?,
            ));
        }
        let physical = match self {
            Self::Fixed(_) | Self::Decimal(_) => P::FIXED_LEN_BYTE_ARRAY,
            Self::Int => P::INT32,
            Self::Long => P::INT64,
            Self::Double => P::DOUBLE,
            Self::Text | Self::Binary => P::BYTE_ARRAY,
            Self::Bool => P::BOOLEAN,
            _ => return Err("unsupported physical kind".into()),
        };
        let mut b = Type::primitive_type_builder(name, physical)
            .with_id(id)
            .with_repetition(rep);
        match self {
            Self::Text => b = b.with_logical_type(Some(LogicalType::String)),
            Self::Fixed(n) => b = b.with_length(*n),
            Self::Decimal(s) => {
                b = b
                    .with_length(16)
                    .with_precision(38)
                    .with_scale(i32::from(*s))
                    .with_logical_type(Some(LogicalType::Decimal {
                        precision: 38,
                        scale: i32::from(*s),
                    }))
            }
            _ => {}
        }
        Ok(Arc::new(b.build()?))
    }
}

pub(super) fn variant(v: &V) -> WireResult<(Vec<u8>, Vec<u8>)> {
    let mut b = VariantBuilder::new();
    match v {
        V::Object(fields) => {
            let mut o = b.new_object();
            for (k, v) in fields {
                let (m, x) = variant(v)?;
                o.insert(k, Variant::try_new(&m, &x)?);
            }
            o.finish();
        }
        V::List(values) => {
            let mut l = b.new_list();
            for v in values {
                let (m, x) = variant(v)?;
                l.append_value(Variant::try_new(&m, &x)?);
            }
            l.finish();
        }
        V::Null => b.append_value(Variant::Null),
        V::Bool(v) => b.append_value(*v),
        V::I64(v) | V::TimestampNs(v) => b.append_value(*v),
        V::U64(v) => b.append_value(Variant::Binary(&v.to_be_bytes())),
        V::F64(bits) => b.append_value(f64::from_bits(*bits)),
        V::Utf8(v) => b.append_value(v.as_str()),
        V::Binary(v) => b.append_value(Variant::Binary(v)),
        V::Decimal { scaled, scale } => b.append_value(Variant::Decimal16(
            VariantDecimal16::try_new(*scaled, *scale)?,
        )),
    }
    Ok(b.finish())
}
pub(super) fn parquet(fields: &[Field], rows: &[Vec<V>]) -> WireResult<Vec<u8>> {
    let fields_schema = fields
        .iter()
        .map(|f| {
            f.kind.schema(
                &f.name,
                Some(f.id),
                if f.required {
                    Repetition::REQUIRED
                } else {
                    Repetition::OPTIONAL
                },
            )
        })
        .collect::<WireResult<Vec<_>>>()?;
    let schema = Arc::new(
        Type::group_type_builder("table")
            .with_fields(fields_schema)
            .build()?,
    );
    let mut out = Vec::new();
    let mut w = SerializedFileWriter::new(&mut out, schema, Default::default())?;
    for chunk in rows.chunks(1024) {
        let mut group = w.next_row_group()?;
        for (i, field) in fields.iter().enumerate() {
            let mut values = Vec::new();
            let mut defs = Vec::new();
            let mut reps = Vec::new();
            let list = matches!(field.kind, Kind::List(_, _));
            let leaf = if let Kind::List(_, ty) = &field.kind {
                ty.as_ref()
            } else {
                &field.kind
            };
            for row in chunk {
                let v = row.get(i).ok_or("incomplete Parquet row")?;
                if matches!(v, V::Null) && !field.required {
                    defs.push(0);
                    if list {
                        reps.push(0);
                    }
                    continue;
                }
                if list {
                    let V::List(items) = v else {
                        return Err("expected list".into());
                    };
                    if items.is_empty() {
                        defs.push(i16::from(!field.required));
                        reps.push(0);
                    }
                    for (j, val) in items.iter().enumerate() {
                        defs.push(1 + i16::from(!field.required));
                        reps.push(i16::from(j != 0));
                        values.push(val);
                    }
                } else {
                    defs.push(i16::from(!field.required));
                    values.push(v);
                }
            }
            let defs = (list || !field.required).then_some(defs.as_slice());
            let reps = list.then_some(reps.as_slice());
            let variants = if *leaf == Kind::Variant {
                values
                    .iter()
                    .map(|v| variant(v))
                    .collect::<WireResult<Vec<_>>>()?
            } else {
                vec![]
            };
            for part in 0..if *leaf == Kind::Variant { 2 } else { 1 } {
                let mut col = group.next_column()?.ok_or("missing Parquet column")?;
                macro_rules! write_col {
                    ($t:ty,$pat:pat,$expr:expr) => {{
                        let mut typed = Vec::with_capacity(values.len());
                        for &v in &values {
                            let $pat = v else {
                                return Err("Parquet column type mismatch".into());
                            };
                            typed.push($expr);
                        }
                        col.typed::<$t>().write_batch(&typed, defs, reps)?;
                    }};
                }
                match leaf {
                    Kind::Variant => {
                        let bytes = variants
                            .iter()
                            .map(|(m, v)| {
                                ByteArray::from(if part == 0 {
                                    m.as_slice()
                                } else {
                                    v.as_slice()
                                })
                            })
                            .collect::<Vec<_>>();
                        col.typed::<ByteArrayType>()
                            .write_batch(&bytes, defs, reps)?;
                    }
                    Kind::Bool => write_col!(BoolType, V::Bool(v), *v),
                    Kind::Double => write_col!(DoubleType, V::F64(bits), f64::from_bits(*bits)),
                    Kind::Long => write_col!(Int64Type, (V::I64(v) | V::TimestampNs(v)), *v),
                    Kind::Int => write_col!(Int32Type, V::I64(v), i32::try_from(*v)?),
                    Kind::Binary => {
                        write_col!(ByteArrayType, V::Binary(v), ByteArray::from(v.as_slice()))
                    }
                    Kind::Text => {
                        write_col!(ByteArrayType, V::Utf8(v), ByteArray::from(v.as_str()))
                    }
                    Kind::Fixed(n) => write_col!(FixedLenByteArrayType, V::Binary(v), {
                        if v.len() != *n as usize {
                            return Err("fixed field width".into());
                        }
                        FixedLenByteArray::from(v.clone())
                    }),
                    Kind::Decimal(s) => {
                        write_col!(FixedLenByteArrayType, V::Decimal { scaled, scale }, {
                            if s != scale {
                                return Err("decimal field scale".into());
                            }
                            FixedLenByteArray::from(scaled.to_be_bytes().to_vec())
                        })
                    }
                    Kind::List(_, _) => return Err("nested physically shredded list".into()),
                }
                col.close()?;
            }
        }
        group.close()?;
    }
    w.close()?;
    Ok(out)
}
/// Verify standard physical IDs, row-group bounds and the strong-column/overflow placement.
pub(super) fn verify_rows(
    bytes: ontobase_traits::Bytes,
    schema: &Value,
    rows: i64,
    objects: bool,
) -> WireResult<()> {
    use arrow_array::{Array, BinaryArray, StructArray};
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    let builder = ParquetRecordBatchReaderBuilder::try_new(bytes)?;
    let meta = builder.metadata();
    let top = meta.file_metadata().schema_descr().root_schema();
    let fields = schema["fields"]
        .as_array()
        .ok_or("missing Iceberg fields")?;
    if meta.file_metadata().num_rows() != rows || fields.len() != top.get_fields().len() {
        return Err("Iceberg/Parquet schema or count mismatch".into());
    }
    for (expected, actual) in fields.iter().zip(top.get_fields()) {
        let info = actual.get_basic_info();
        if !info.has_id()
            || Some(i64::from(info.id())) != expected["id"].as_i64()
            || Some(actual.name()) != expected["name"].as_str()
        {
            return Err("Iceberg/Parquet field ID mismatch".into());
        }
        if expected["type"] == "variant"
            && info.logical_type_ref()
                != Some(&LogicalType::Variant {
                    specification_version: Some(1),
                })
        {
            return Err("missing Parquet VARIANT annotation".into());
        }
    }
    if meta.row_groups().iter().any(|g| {
        g.num_rows() < 0
            || g.num_rows() > 1024
            || g.total_byte_size() < 0
            || g.total_byte_size() > 512 << 20
    }) {
        return Err("row-group exceeds local archive profile".into());
    }
    let mut seen = 0i64;
    for batch in builder.with_batch_size(256).build()? {
        let batch = batch?;
        seen = seen
            .checked_add(i64::try_from(batch.num_rows())?)
            .ok_or("row count overflow")?;
        if objects {
            let tail = batch
                .column_by_name("_variant_overflow")
                .and_then(|v| v.as_any().downcast_ref::<StructArray>())
                .ok_or("missing logical VARIANT")?;
            let bytes = |key: &str| {
                tail.column_by_name(key)
                    .and_then(|a| a.as_any().downcast_ref::<BinaryArray>())
                    .ok_or("missing Variant binary child")
            };
            let meta = bytes("metadata")?;
            let val = bytes("value")?;
            for row in 0..batch.num_rows() {
                let Variant::Object(obj) = Variant::try_new(meta.value(row), val.value(row))?
                else {
                    return Err("overflow must be a Variant object".into());
                };
                for entry in obj.iter_try() {
                    let (name, _) = entry?;
                    let p = name
                        .strip_prefix("p_")
                        .filter(|v| {
                            v.len() == 8
                                && v.bytes()
                                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                        })
                        .ok_or("invalid overflow path")?;
                    if batch
                        .column_by_name(&format!("p_{p}"))
                        .is_some_and(|field| field.is_valid(row))
                    {
                        return Err(
                            "predicate is both shredded and present in Variant overflow".into()
                        );
                    }
                }
            }
        }
    }
    if seen != rows {
        return Err("truncated Parquet table".into());
    }
    Ok(())
}
