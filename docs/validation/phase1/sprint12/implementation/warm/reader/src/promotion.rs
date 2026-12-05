//! Check the actual two policy-scoped releases using only the published formats.
use crate::{DType, FromArrowType, Result};
use arrow_array::{Array, BinaryArray, Int64Array, ListArray, RecordBatch, UInt64Array};
use arrow_schema::{DataType, Field, Schema};
use parquet_variant::Variant;
use std::{collections::BTreeSet, fs, path::Path, sync::Arc};
use vortex::{
    VortexSessionDefault,
    array::{VortexSessionExecute, arrow::ArrowArrayExecutor, stream::ArrayStreamExt},
    file::OpenOptionsSessionExt,
    session::VortexSession,
};

const ENTITY_PREFIX: u64 = (2 << 56) | (1 << 40);

fn column<'a, T: 'static>(batch: &'a RecordBatch, name: &str) -> Result<&'a T> {
    batch
        .column_by_name(name)
        .and_then(|a| a.as_any().downcast_ref())
        .ok_or_else(|| format!("missing or invalid column {name}").into())
}

pub async fn verify(root: &Path) -> Result<()> {
    let session = VortexSession::default();
    let mut ctx = session.create_execution_ctx();
    for (domain, disclosed) in [("reader", false), ("schema", true)] {
        let files = fs::read_dir(root.join(domain).join("warm"))?
            .map(|r| r.map(|e| e.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        let files = files
            .iter()
            .filter(|p| p.extension().is_some_and(|e| e == "vortex"))
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 1, "unexpected number of published warm blocks");
        let path = files[0];
        let strong = if disclosed {
            &[2, 4, 5, 6, 7][..]
        } else {
            &[2, 4, 5][..]
        };
        let mut fields = vec![
            Field::new("entity", DataType::UInt64, false),
            Field::new("valid_start_ns", DataType::Int64, false),
            Field::new("valid_end_ns", DataType::Int64, true),
        ];
        for p in strong {
            fields.push(Field::new(
                format!("p_{p:08x}"),
                DataType::List(Arc::new(Field::new("item", DataType::UInt64, false))),
                true,
            ));
        }
        for name in ["_variant_metadata", "_variant_overflow"] {
            fields.push(Field::new(name, DataType::Binary, false));
        }
        let schema = Schema::new(fields);
        let file = session.open_options().open_path(path).await?;
        assert_eq!(file.dtype(), &DType::from_arrow(&schema));
        let arr = file.scan()?.into_array_stream()?.read_all().await?;
        let batch = arr.execute_record_batch(&schema, &mut ctx)?;
        let ids = column::<UInt64Array>(&batch, "entity")?;
        let starts = column::<Int64Array>(&batch, "valid_start_ns")?;
        let ends = column::<Int64Array>(&batch, "valid_end_ns")?;
        let meta = column::<BinaryArray>(&batch, "_variant_metadata")?;
        let tail = column::<BinaryArray>(&batch, "_variant_overflow")?;
        let mut seen = BTreeSet::new();
        assert_eq!(ids.len(), 100);
        for i in 0..ids.len() {
            let id = ids
                .value(i)
                .checked_sub(ENTITY_PREFIX)
                .ok_or("incorrect entity route")?;
            assert!((1..=100).contains(&id) && seen.insert(id));
            assert!(starts.is_valid(i) && ends.is_valid(i));
            assert_eq!((starts.value(i), ends.value(i)), (0, 10));
            for &p in strong {
                let list = column::<ListArray>(&batch, &format!("p_{p:08x}"))?;
                let upto = match p {
                    2 => 100,
                    4 => 5,
                    5 => 1,
                    _ => 0,
                };
                assert_eq!(list.is_valid(i), id <= upto);
                if id <= upto {
                    let vals = list.value(i);
                    let vals = vals
                        .as_any()
                        .downcast_ref::<UInt64Array>()
                        .ok_or("invalid entity value")?;
                    assert_eq!(vals.len(), 1);
                    assert!(vals.is_valid(0));
                    assert_eq!(vals.value(0), ENTITY_PREFIX + 10);
                }
            }
            let value = Variant::try_new(meta.value(i), tail.value(i))?;
            let obj = value.as_object().ok_or("expected Variant object")?;
            assert_eq!(obj.len(), usize::from(id <= 4));
            for (k, v) in obj.iter() {
                assert_eq!(k, "p_00000003");
                let list = v.as_list().ok_or("expected Variant list")?;
                let values = list.iter().collect::<Vec<_>>();
                let [Variant::Decimal16(target)] = &values[..] else {
                    return Err("incorrect tail type".into());
                };
                assert_eq!(
                    (target.integer(), target.scale()),
                    (i128::from(ENTITY_PREFIX + 10), 0)
                );
            }
        }
        println!(
            "official_vortex=0.69.0 domain={domain} rows_checked={} strong_columns={} 4pct_overflow_rows=4 5pct_strong_rows=5 core_rows=1 all_null_core_columns={} mismatches=0",
            seen.len(),
            strong.len(),
            usize::from(disclosed) * 2
        );
    }
    Ok(())
}
