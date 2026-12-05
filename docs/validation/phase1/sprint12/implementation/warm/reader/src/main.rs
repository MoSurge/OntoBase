//! Independent verifier. No OntoBase crate is linked into this process.
#![forbid(unsafe_code)]
mod promotion;
use arrow_array::{Array, Int64Array, UInt64Array};
use arrow_ipc::reader::FileReader;
use std::{collections::BTreeSet, error::Error, fs, path::Path};
use vortex::array::dtype::{DType, arrow::FromArrowType};
use vortex::{
    VortexSessionDefault,
    array::{VortexSessionExecute, arrow::ArrowArrayExecutor, stream::ArrayStreamExt},
    file::OpenOptionsSessionExt,
    session::VortexSession,
};
type Result<T> = std::result::Result<T, Box<dyn Error>>;
async fn verify(dir: &Path) -> Result<()> {
    let session = VortexSession::default();
    let mut ctx = session.create_execution_ctx();
    let mut inputs = fs::read_dir(dir)?
        .filter_map(|r| r.ok().map(|r| r.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "vortex"))
        .collect::<Vec<_>>();
    inputs.sort();
    if inputs.is_empty() {
        return Err("missing VTXF inputs".into());
    }
    for path in inputs {
        let mut expected =
            FileReader::try_new(fs::File::open(path.with_extension("arrow"))?, None)?;
        let schema = expected.schema();
        let file = session.open_options().open_path(&path).await?;
        assert_eq!(file.dtype(), &DType::from_arrow(schema.as_ref()));
        let arr = file.scan()?.into_array_stream()?.read_all().await?;
        let official = arr.execute_record_batch(&schema, &mut ctx)?;
        let mut rows = 0;
        for b in &mut expected {
            let b = b?;
            assert_eq!(official.slice(rows, b.num_rows()), b);
            rows += b.num_rows();
        }
        assert_eq!(rows, official.num_rows());
        println!(
            "official=0.69.0 file={} rows={} fields={} mismatches=0",
            path.file_name().ok_or("filename")?.display(),
            rows,
            schema.fields.len()
        );
        if path.file_stem().is_some_and(|x| x == "telemetry") {
            let get = |name| official.column_by_name(name).ok_or("missing");
            let seq = get("sample_seq")?
                .as_any()
                .downcast_ref::<UInt64Array>()
                .ok_or("sequence")?;
            let ids = get("stream_id")?
                .as_any()
                .downcast_ref::<UInt64Array>()
                .ok_or("stream")?;
            let ts = get("event_ns")?
                .as_any()
                .downcast_ref::<Int64Array>()
                .ok_or("time")?;
            let values = get("reading")?
                .as_any()
                .downcast_ref::<Int64Array>()
                .ok_or("reading")?;
            let mut sums = vec![0_i64];
            for i in 0..rows {
                assert_eq!(
                    (ids.value(i), seq.value(i), ts.value(i)),
                    (u64::MAX, i as u64, i as i64 * 10_000_000)
                );
                sums.push(sums[i] + values.value(i));
            }
            let mut hits = BTreeSet::new();
            for (enter, threshold) in [(true, 850), (false, 780)] {
                let mut start = None;
                for k in 2999..rows {
                    let x = sums[k + 1] - sums[k + 1 - 3000];
                    if (enter && x >= 3000 * threshold) || (!enter && x <= 3000 * threshold) {
                        let began = *start.get_or_insert(k);
                        if k - began == 6000 {
                            hits.insert(k);
                        }
                    } else {
                        start = None;
                    }
                }
            }
            assert_eq!(rows, 120000);
            assert_eq!(hits, BTreeSet::from([17499, 37499, 67499, 97499]));
            println!("120000 unique events; duplicate=0 missing=0 four transitions={hits:?}");
        }
    }
    Ok(())
}
fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next().ok_or("expected fixture directory")?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    if first == "--promotion" {
        let dir = args.next().ok_or("expected publication directory")?;
        rt.block_on(promotion::verify(Path::new(&dir)))
    } else {
        rt.block_on(verify(Path::new(&first)))
    }
}
