//! Materialize one authorized block according to its frozen predicate declarations.
use super::shred::{BlockPlan, WarmValue};
use crate::invalid;
use arrow_array::{
    Array, ArrayRef, BinaryArray, BooleanArray, Decimal128Array, Float64Array, Int64Array,
    ListArray, RecordBatch, StringArray, UInt64Array,
};
use arrow_buffer::{NullBuffer, OffsetBuffer};
use arrow_schema::{Field, Schema};
use ontobase_traits::{Result, ValueType};
use parquet_variant::{Variant, VariantBuilder, VariantDecimal16};
use std::{collections::BTreeMap, sync::Arc};
fn bad() -> ontobase_traits::Error {
    invalid(
        "object value",
        "value conflicts with the frozen predicate type",
    )
}
fn fits(ty: ValueType, v: &WarmValue) -> bool {
    match (ty, v) {
        (ValueType::Decimal128 { scale }, WarmValue::Decimal { scale: s, scaled }) => {
            *s == scale.get() && scaled.unsigned_abs() < 10_u128.pow(38)
        }
        (ValueType::Bool, WarmValue::Bool(_))
        | (ValueType::Node, WarmValue::U64(_))
        | (ValueType::Int64, WarmValue::I64(_))
        | (ValueType::TimestampNs, WarmValue::TimestampNs(_))
        | (ValueType::Float64, WarmValue::F64(_))
        | (ValueType::Utf8, WarmValue::Utf8(_)) => true,
        _ => false,
    }
}
fn scalar(v: &WarmValue) -> Result<Variant<'_, '_>> {
    Ok(match v {
        WarmValue::U64(x) => {
            Variant::Decimal16(VariantDecimal16::try_new(i128::from(*x), 0).map_err(|_| bad())?)
        }
        WarmValue::I64(x) | WarmValue::TimestampNs(x) => Variant::Int64(*x),
        WarmValue::Decimal { scaled, scale } => {
            Variant::Decimal16(VariantDecimal16::try_new(*scaled, *scale).map_err(|_| bad())?)
        }
        WarmValue::F64(x) => Variant::Double(f64::from_bits(*x)),
        WarmValue::Bool(x) => Variant::from(*x),
        WarmValue::Utf8(x) => Variant::from(x.as_str()),
        _ => return Err(bad()),
    })
}
fn list_column(plan: &BlockPlan, p: u32, t: ValueType) -> Result<ArrayRef> {
    let mut flat = Vec::new();
    let mut lengths = Vec::new();
    let mut present = Vec::new();
    for row in &plan.rows {
        let vals = row.properties.get(&p);
        present.push(vals.is_some());
        let vals = vals.map(Vec::as_slice).unwrap_or_default();
        if vals.len() > i32::MAX as usize - flat.len() || !vals.iter().all(|v| fits(t, v)) {
            return Err(bad());
        }
        flat.extend(vals);
        lengths.push(vals.len());
    }
    macro_rules! collect {
        ($pat:pat=>$v:expr) => {
            flat.iter()
                .map(|value| match *value {
                    $pat => Ok($v),
                    _ => Err(bad()),
                })
                .collect::<Result<Vec<_>>>()?
        };
    }
    let elements: ArrayRef = match t {
        ValueType::Bool => Arc::new(BooleanArray::from(collect!(WarmValue::Bool(v)=>*v))),
        ValueType::Node => Arc::new(UInt64Array::from(collect!(WarmValue::U64(v)=>*v))),
        ValueType::Int64 => Arc::new(Int64Array::from(collect!(WarmValue::I64(v)=>*v))),
        ValueType::TimestampNs => {
            Arc::new(Int64Array::from(collect!(WarmValue::TimestampNs(v)=>*v)))
        }
        ValueType::Float64 => Arc::new(Float64Array::from(
            collect!(WarmValue::F64(v)=>f64::from_bits(*v)),
        )),
        ValueType::Utf8 => Arc::new(StringArray::from(collect!(WarmValue::Utf8(v)=>v.as_str()))),
        ValueType::Decimal128 { scale } => Arc::new(
            Decimal128Array::from(collect!(WarmValue::Decimal{scaled,..}=>*scaled))
                .with_precision_and_scale(38, scale.get() as i8)
                .map_err(|_| bad())?,
        ),
        _ => return Err(bad()),
    };
    let field = Arc::new(Field::new("item", elements.data_type().clone(), false));
    let col = ListArray::try_new(
        field,
        OffsetBuffer::from_lengths(lengths),
        elements,
        Some(NullBuffer::from(present)),
    )
    .map_err(|_| bad())?;
    Ok(Arc::new(col))
}

pub fn encode_block(plan: &BlockPlan, types: &BTreeMap<u32, ValueType>) -> Result<Vec<u8>> {
    super::encode(&[block_batch(plan, types)?])
}
pub(super) fn block_batch(
    plan: &BlockPlan,
    types: &BTreeMap<u32, ValueType>,
) -> Result<RecordBatch> {
    let mut columns: Vec<(String, ArrayRef, bool)> = vec![
        (
            "entity".into(),
            Arc::new(UInt64Array::from_iter_values(
                plan.rows.iter().map(|r| r.entity),
            )),
            false,
        ),
        (
            "valid_start_ns".into(),
            Arc::new(Int64Array::from_iter_values(
                plan.rows.iter().map(|r| r.start),
            )),
            false,
        ),
        (
            "valid_end_ns".into(),
            Arc::new(Int64Array::from_iter(plan.rows.iter().map(|r| r.end))),
            true,
        ),
    ];
    for &p in &plan.promoted {
        columns.push((
            format!("p_{p:08x}"),
            list_column(plan, p, *types.get(&p).ok_or_else(bad)?)?,
            true,
        ));
    }
    let mut metadata = Vec::new();
    let mut values = Vec::new();
    for row in &plan.rows {
        let mut builder = VariantBuilder::new();
        let mut object = builder.new_object();
        for (p, vals) in &row.properties {
            if plan.promoted.contains(p) {
                continue;
            }
            let ty = *types.get(p).ok_or_else(bad)?;
            let name = format!("p_{p:08x}");
            let mut list = object.new_list(&name);
            for v in vals {
                if !fits(ty, v) {
                    return Err(bad());
                }
                list.try_append_value(scalar(v)?).map_err(|_| bad())?;
            }
            list.finish();
        }
        object.finish();
        let (m, v) = builder.finish();
        metadata.push(m);
        values.push(v);
    }
    for (name, bufs) in [
        ("_variant_metadata", metadata),
        ("_variant_overflow", values),
    ] {
        columns.push((
            name.to_string(),
            Arc::new(BinaryArray::from_iter_values(bufs.iter())),
            false,
        ));
    }
    let schema = Schema::new(
        columns
            .iter()
            .map(|(name, a, nullable)| Field::new(name, a.data_type().clone(), *nullable))
            .collect::<Vec<_>>(),
    );
    let batch = RecordBatch::try_new(
        Arc::new(schema),
        columns.into_iter().map(|(_, a, _)| a).collect(),
    )
    .map_err(|_| bad())?;
    Ok(batch)
}
fn down<A: 'static>(a: &ArrayRef) -> Result<&A> {
    a.as_any().downcast_ref::<A>().ok_or_else(bad)
}
fn decode_value(ty: ValueType, v: Variant<'_, '_>) -> Result<WarmValue> {
    Ok(match (ty, v) {
        (ValueType::Node, Variant::Decimal16(d)) if d.scale() == 0 => {
            WarmValue::U64(u64::try_from(d.integer()).map_err(|_| bad())?)
        }
        (ValueType::Int64, Variant::Int64(x)) => WarmValue::I64(x),
        (ValueType::TimestampNs, Variant::Int64(x)) => WarmValue::TimestampNs(x),
        (ValueType::Float64, Variant::Double(x)) => WarmValue::F64(x.to_bits()),
        (ValueType::Decimal128 { scale }, Variant::Decimal16(d)) if d.scale() == scale.get() => {
            WarmValue::Decimal {
                scaled: d.integer(),
                scale: d.scale(),
            }
        }
        (ValueType::Bool, Variant::BooleanTrue) => WarmValue::Bool(true),
        (ValueType::Bool, Variant::BooleanFalse) => WarmValue::Bool(false),
        (ValueType::Utf8, x) => WarmValue::Utf8(x.as_string().ok_or_else(bad)?.to_owned()),
        _ => return Err(bad()),
    })
}
fn decode_elements(ty: ValueType, a: ArrayRef) -> Result<Vec<WarmValue>> {
    if a.is_empty() || a.null_count() != 0 {
        return Err(bad());
    }
    macro_rules! read {
        ($array:ty,$map:expr) => {{
            let x = down::<$array>(&a)?;
            (0..x.len()).map(|i| $map(x.value(i))).collect()
        }};
    }
    Ok(match ty {
        ValueType::Node => read!(UInt64Array, WarmValue::U64),
        ValueType::Int64 => read!(Int64Array, WarmValue::I64),
        ValueType::TimestampNs => read!(Int64Array, WarmValue::TimestampNs),
        ValueType::Float64 => read!(Float64Array, |x: f64| WarmValue::F64(x.to_bits())),
        ValueType::Bool => read!(BooleanArray, WarmValue::Bool),
        ValueType::Utf8 => read!(StringArray, |x: &str| WarmValue::Utf8(x.to_owned())),
        ValueType::Decimal128 { scale }
            if a.data_type() == &arrow_schema::DataType::Decimal128(38, scale.get() as i8) =>
        {
            read!(Decimal128Array, |x| WarmValue::Decimal {
                scaled: x,
                scale: scale.get()
            })
        }
        _ => return Err(bad()),
    })
}
fn pred(name: &str) -> Result<u32> {
    let hex = name.strip_prefix("p_").ok_or_else(bad)?;
    if hex.len() != 8
        || !hex
            .bytes()
            .all(|x| x.is_ascii_digit() || (b'a'..=b'f').contains(&x))
    {
        return Err(bad());
    }
    u32::from_str_radix(hex, 16).map_err(|_| bad())
}
/// Reassemble the logical object with its schema-bound units and check the placement invariant.
pub fn decode_block(
    file: &arrow_buffer::Buffer,
    digest: blake3::Hash,
    types: &BTreeMap<u32, ValueType>,
) -> Result<Vec<super::shred::ObjectRow>> {
    use std::collections::BTreeSet;
    let mut rows = Vec::new();
    for b in super::project(file, digest, &[])? {
        let get = |name: &str| b.column_by_name(name).ok_or_else(bad);
        let ids = down::<UInt64Array>(get("entity")?)?;
        let starts = down::<Int64Array>(get("valid_start_ns")?)?;
        let ends = down::<Int64Array>(get("valid_end_ns")?)?;
        let meta = down::<BinaryArray>(get("_variant_metadata")?)?;
        let tail = down::<BinaryArray>(get("_variant_overflow")?)?;
        if ids.null_count() + starts.null_count() + meta.null_count() + tail.null_count() != 0 {
            return Err(bad());
        }
        let mut promoted = BTreeSet::new();
        let mut lists = Vec::new();
        for f in b.schema().fields() {
            let name = f.name().as_str();
            if [
                "entity",
                "valid_start_ns",
                "valid_end_ns",
                "_variant_metadata",
                "_variant_overflow",
            ]
            .contains(&name)
            {
                continue;
            }
            let p = pred(name)?;
            promoted.insert(p);
            lists.push((
                p,
                *types.get(&p).ok_or_else(bad)?,
                down::<ListArray>(get(name)?)?,
            ));
        }
        for i in 0..b.num_rows() {
            let mut typed = BTreeMap::new();
            for &(p, ty, list) in &lists {
                if list.is_valid(i) {
                    typed.insert(p, decode_elements(ty, list.value(i))?);
                }
            }
            let v = Variant::try_new(meta.value(i), tail.value(i)).map_err(|_| bad())?;
            let object = v.as_object().ok_or_else(bad)?;
            let mut overflow = BTreeMap::new();
            for (key, v) in object.iter() {
                let p = pred(key)?;
                let ty = *types.get(&p).ok_or_else(bad)?;
                let list = v.as_list().ok_or_else(bad)?;
                if list.is_empty() {
                    return Err(bad());
                }
                let values = list
                    .iter()
                    .map(|v| decode_value(ty, v))
                    .collect::<Result<Vec<_>>>()?;
                if overflow.insert(p, values).is_some() {
                    return Err(bad());
                }
            }
            let properties = BlockPlan::reconstruct(typed, overflow, &promoted)?;
            if properties
                .values()
                .any(|v| v.windows(2).any(|p| p[0] >= p[1]))
            {
                return Err(bad());
            }
            let end = ends.is_valid(i).then(|| ends.value(i));
            if end.is_some_and(|x| x <= starts.value(i)) {
                return Err(bad());
            }
            rows.push(super::shred::ObjectRow {
                entity: ids.value(i),
                start: starts.value(i),
                end,
                properties,
            });
        }
    }
    Ok(rows)
}
