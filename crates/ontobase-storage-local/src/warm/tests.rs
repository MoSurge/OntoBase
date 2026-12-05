use super::{archive::*, shred::*, *};
use arrow_array::{
    Array, ArrayRef, BinaryArray, BooleanArray, Decimal128Array, Int64Array, ListArray,
    RecordBatch, StringArray, UInt64Array, types::Int64Type,
};
use arrow_schema::{DataType, Field, Schema};
use ontobase_traits::{DecimalScale, ValueType};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::Arc,
    time::Instant,
};
fn output(name: &str, data: &[u8], batches: &[RecordBatch]) {
    if let Some(dir) = std::env::var_os("ONTOBASE_WARM_VALIDATION_DIR") {
        let dir = Path::new(&dir);
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(format!("{name}.vortex")), data).unwrap();
        let f = fs::File::create(dir.join(format!("{name}.arrow"))).unwrap();
        let mut ipc = arrow_ipc::writer::FileWriter::try_new(f, &batches[0].schema()).unwrap();
        for b in batches {
            ipc.write(b).unwrap();
        }
        ipc.finish().unwrap();
    }
}
fn make_rows(occurs: usize, epoch: usize) -> Vec<ObjectRow> {
    (0..100)
        .map(|i| {
            let mut p = BTreeMap::new();
            if i < occurs {
                p.insert(
                    u32::MAX,
                    if i == 0 {
                        (0..10)
                            .map(WarmValue::I64)
                            .chain([WarmValue::I64(0); 1])
                            .collect()
                    } else {
                        vec![WarmValue::I64(-7)]
                    },
                );
            }
            if i < 5 {
                p.insert(
                    2,
                    vec![WarmValue::Decimal {
                        scaled: 10_i128.pow(38) - 1,
                        scale: 18,
                    }],
                );
            }
            if i < 6 {
                p.insert(3, vec![WarmValue::Utf8("湖🦦".repeat(100))]);
            }
            if i == 1 {
                p.insert(0x80000000, vec![WarmValue::U64(u64::MAX)]);
            }
            ObjectRow {
                entity: u64::MAX - i as u64,
                start: if epoch == 0 { i64::MIN } else { 0 },
                end: if epoch == 0 { Some(0) } else { None },
                properties: p,
            }
        })
        .collect()
}
fn types() -> BTreeMap<u32, ValueType> {
    BTreeMap::from([
        (u32::MAX, ValueType::Int64),
        (
            2,
            ValueType::Decimal128 {
                scale: DecimalScale::new(18).unwrap(),
            },
        ),
        (3, ValueType::Utf8),
        (0x80000000, ValueType::Node),
        (99, ValueType::Bool),
    ])
}
#[test]
fn w1_threshold_collision_order_and_w2_block_migration() {
    let core = BTreeSet::from([0x80000000, 99]);
    let types = types();
    for (epoch, occurs) in [(0, 4), (1, 5)] {
        let rows = make_rows(occurs, epoch);
        let block = plan_blocks(rows.clone(), &core, 100).unwrap().remove(0);
        assert_eq!(block.promoted.contains(&u32::MAX), occurs == 5);
        assert!(
            block
                .promoted
                .is_superset(&BTreeSet::from([2, 3, 99, 0x80000000]))
        );
        assert_eq!(block.rows.len(), 100);
        for shift in [2, 7, 94] {
            let mut shuffled = rows.clone();
            shuffled.rotate_left(shift);
            assert_eq!(plan_blocks(shuffled, &core, 100).unwrap()[0], block);
        }
        let collided = plan_with_digest(rows, &core, 100, |_| [0; 32]).unwrap();
        let sets: Vec<_> = collided[0]
            .rows
            .iter()
            .map(|r| (r.properties.keys().copied().collect::<Vec<_>>(), r.entity))
            .collect();
        assert!(sets.is_sorted());
        assert!(sets.windows(2).any(|p| p[0].0 != p[1].0));
        let bytes = encode_block(&block, &types).unwrap();
        let digest = blake3::hash(&bytes);
        let batch = object::block_batch(&block, &types).unwrap();
        output(&format!("objects_{epoch}"), &bytes, &[batch]);
        let buffer = Buffer::from_slice_ref(&bytes);
        assert_eq!(decode_block(&buffer, digest, &types).unwrap(), block.rows);
        let proj = project(&buffer, digest, &["entity", "_variant_overflow"]).unwrap();
        assert_eq!(proj[0].num_columns(), 2);
    }
    assert!(plan_blocks(Vec::new(), &core, 10).unwrap().is_empty());
    let mut reg = FieldRegistry::default();
    reg.register([u32::MAX, 1, 0x80000000]).unwrap();
    let frozen = reg.entries().clone();
    let mut reopened = FieldRegistry::restore(frozen.clone()).unwrap();
    reopened.register([3, 1]).unwrap();
    assert!(frozen.iter().all(|(p, id)| reopened.entries()[p] == *id));
    assert!(FieldRegistry::restore(BTreeMap::from([(3, 1024), (4, 1024)])).is_err());
    assert!(
        BlockPlan::reconstruct(
            BTreeMap::from([(3, vec![])]),
            BTreeMap::from([(3, vec![])]),
            &BTreeSet::from([3])
        )
        .is_err()
    );
    println!(
        "W1 100 rows occurrences 4/5/6/1/0; W2 promotion 4→5, historical full rows 200/200, collision splits and 6 permutations exact"
    );
}
fn mixed() -> RecordBatch {
    let arr: Vec<(&str, ArrayRef)> = vec![
        (
            "highest_id",
            Arc::new(UInt64Array::from(vec![
                Some(2),
                None,
                Some(u64::MAX),
                Some(1 << 63),
            ])),
        ),
        (
            "time",
            Arc::new(Int64Array::from(vec![
                Some(0),
                Some(i64::MIN),
                Some(i64::MAX),
                None,
            ])),
        ),
        (
            "text",
            Arc::new(StringArray::from(vec![
                Some("skip"),
                None,
                Some(""),
                Some("μ湖🌊"),
            ])),
        ),
        (
            "blob",
            Arc::new(BinaryArray::from(vec![
                Some(&b"a"[..]),
                Some(&b""[..]),
                None,
                Some(&[0, 255][..]),
            ])),
        ),
        (
            "decimal",
            Arc::new(
                Decimal128Array::from(vec![
                    Some(0),
                    Some(1 - 10_i128.pow(38)),
                    None,
                    Some(10_i128.pow(38) - 1),
                ])
                .with_precision_and_scale(38, 18)
                .unwrap(),
            ),
        ),
        (
            "bool",
            Arc::new(BooleanArray::from(vec![
                None,
                Some(false),
                Some(true),
                None,
            ])),
        ),
        (
            "list",
            Arc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(vec![
                Some(vec![Some(9)]),
                None,
                Some(vec![]),
                Some(vec![Some(1), None]),
            ])),
        ),
    ];
    let schema = Schema::new(
        arr.iter()
            .map(|(name, a)| Field::new(*name, a.data_type().clone(), true))
            .collect::<Vec<_>>(),
    );
    RecordBatch::try_new(Arc::new(schema), arr.into_iter().map(|(_, v)| v).collect()).unwrap()
}
#[test]
fn w3_standard_nullable_multiblock_and_corruption() {
    let b = mixed();
    let batches = vec![b.slice(1, 1), b.slice(2, 2)];
    let file = encode(&batches).unwrap();
    let digest = blake3::hash(&file);
    output("mixed", &file, &batches);
    let memory: Buffer = Buffer::from_slice_ref(&file);
    assert_eq!(project(&memory, digest, &[]).unwrap(), batches);
    let cols = project(&memory, digest, &["highest_id"]).unwrap();
    let values = cols[0].column(0).to_data().buffers()[0].clone();
    let ptr = values.as_ptr() as usize;
    let first = memory.as_ptr() as usize;
    assert!((first..first + memory.len()).contains(&ptr));
    drop(memory);
    assert_eq!(cols[1].column(0).data_type(), &DataType::UInt64);
    for i in [0, 1, file.len() - 6, file.len() - 1] {
        let mut v = file.clone();
        v[i] ^= 255;
        let buf = Buffer::from_slice_ref(&v);
        assert!(project(&buf, blake3::hash(&v), &[]).is_err());
    }
    println!(
        "W3 sliced arrays chunks=2 nullable columns=7; address and retained owner verified; tampered files rejected 4/4"
    );
}
fn sample(seq: u64) -> RawSample {
    let value = match seq {
        0..4000 | 43000..51000 | 103000..120000 => {
            if seq.is_multiple_of(2) {
                851
            } else {
                779
            }
        }
        4000..7000 | 10000..21000 | 60000..71000 => 885,
        30000..41000 | 90000..101000 => 745,
        _ => 815,
    };
    RawSample {
        seq,
        at_ns: seq as i64 * 10_000_000,
        value,
    }
}
#[test]
fn w4_archive_ttl_and_replayed_input() {
    let rows = telemetry(7, 0, [sample(0), sample(1), sample(0)]).unwrap();
    assert_eq!(rows[0].num_rows(), 2);
    let mut bad = sample(0);
    bad.value += 1;
    assert!(telemetry(7, 0, [sample(0), bad]).is_err());
    assert!(telemetry(7, 0, [sample(1)]).is_err());
    let dir = tempfile::tempdir().unwrap();
    let archive = EpisodeArchive::open(dir.path()).unwrap();
    let scope = ArchiveScope {
        tenant: 1,
        branch: "main".into(),
        generation: 5,
        epoch: 3,
        schema: 1,
        domain: [31; 32],
    };
    let r1 = archive.store(scope.clone(), 10, &rows).unwrap();
    let old = archive.pin(&scope, &r1, 9).unwrap();
    assert_eq!(archive.evict_expired(9).unwrap(), 0);
    assert_eq!(archive.evict_expired(10).unwrap(), 1);
    let mut next = scope.clone();
    next.epoch += 1;
    let r2 = archive
        .store(next.clone(), 20, &telemetry(7, 0, [sample(0)]).unwrap())
        .unwrap();
    assert_eq!(old.project(&[]).unwrap(), rows);
    assert!(archive.pin(&scope, &r2, 11).is_err());
    let mut low = scope.clone();
    low.domain = [0; 32];
    assert!(archive.pin(&low, &r1, 11).is_err());
    let mut sibling = scope.clone();
    sibling.branch = "review".into();
    assert!(archive.pin(&sibling, &r1, 11).is_err());
    let descriptor = dir.path().join("pinned.catalog");
    let hash = blake3::hash(&r1.manifest_bytes());
    fs::write(&descriptor, r1.manifest_bytes()).unwrap();
    drop(r1);
    drop(archive);
    let reopen = EpisodeArchive::open(dir.path()).unwrap();
    let bytes = fs::read(descriptor).unwrap();
    let r1 = EpisodeRef::from_manifest(&scope, &bytes, hash).unwrap();
    assert!(EpisodeRef::from_manifest(&sibling, &bytes, hash).is_err());
    assert!(EpisodeRef::from_manifest(&scope, &bytes, blake3::hash(b"stale ref")).is_err());
    assert_eq!(
        reopen.pin(&scope, &r1, 99).unwrap().project(&[]).unwrap(),
        rows
    );
    assert_eq!(
        reopen.pin(&next, &r2, 99).unwrap().project(&[]).unwrap()[0].num_rows(),
        1
    );
    println!(
        "W4 archive TTL t-1/t, 2 epochs, reopened old/new + pinned reader, denied authorization domain, duplicate/conflicting raw replay verified"
    );
}
#[test]
#[ignore = "Sprint 12 Release telemetry interoperability workload"]
fn w4_release_120000() {
    let n = 120000;
    let rows = telemetry(u64::MAX, 0, (0..n).map(sample).chain([sample(93)])).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("telemetry.vortex");
    let t = Instant::now();
    let bytes = encode(&rows).unwrap();
    let write = t.elapsed();
    {
        use std::io::Write;
        let mut file = fs::File::create(&path).unwrap();
        file.write_all(&bytes).unwrap();
        file.sync_all().unwrap();
    }
    let persisted = t.elapsed();
    let digest = blake3::hash(&bytes);
    let t = Instant::now();
    let mem = load(&path).unwrap();
    let all = project(&mem, digest, &[]).unwrap();
    let read = t.elapsed();
    assert_eq!(all, rows);
    let t = Instant::now();
    let col = project(&mem, digest, &["reading"]).unwrap();
    let read_col = t.elapsed();
    let mut total = 0;
    let begin = mem.as_ptr() as usize;
    for b in col {
        let v = b.column(0).to_data().buffers()[0].clone();
        let addr = v.as_ptr() as usize;
        assert!((begin..begin + mem.len()).contains(&addr));
        total += v.len();
    }
    assert_eq!(total, 960000);
    output("telemetry", &bytes, &rows);
    println!(
        "W4 input=120001 durable_replay=1 unique=120000 chunks={} file_bytes={} encode_us={} encode_write_fsync_us={} read_verify_all_us={} project_verify_one_us={} projected_value_bytes={} payload_copy_after_load=0 initial_owned_read_bytes={}",
        rows.len(),
        bytes.len(),
        write.as_micros(),
        persisted.as_micros(),
        read.as_micros(),
        read_col.as_micros(),
        total,
        mem.len()
    );
}
#[test]
fn w2_adjacent_physical_blocks_and_double_occupancy() {
    let mut snapshot_rows = Vec::new();
    for epoch in 0..2 {
        let mut chosen = None;
        // Distinct sparse signatures interleave both cohorts under the real BLAKE3 clustering.
        // Freeze the first deterministic fixture producing the specified 4/5 boundary.
        for page in 0..100_u32 {
            let rows = (0..200_u32)
                .map(|i| {
                    let mut p = BTreeMap::from([(
                        1000 + 200 * page + i,
                        vec![WarmValue::I64(i64::from(i))],
                    )]);
                    if i < 9 {
                        p.insert(42, vec![WarmValue::I64(i64::from(i))]);
                    }
                    ObjectRow {
                        entity: u64::from(i),
                        start: epoch,
                        end: None,
                        properties: p,
                    }
                })
                .collect();
            let blocks = plan_blocks(rows, &BTreeSet::new(), 100).unwrap();
            let n = blocks[0]
                .rows
                .iter()
                .filter(|r| r.properties.contains_key(&42))
                .count();
            if n == 4 + epoch as usize {
                chosen = Some(blocks);
                break;
            }
        }
        let blocks = chosen.unwrap();
        let mut restored = Vec::new();
        for (i, b) in blocks.into_iter().enumerate() {
            let ts = b
                .rows
                .iter()
                .flat_map(|r| r.properties.keys().map(|k| (*k, ValueType::Int64)))
                .collect::<BTreeMap<_, _>>();
            let bytes = encode_block(&b, &ts).unwrap();
            let digest = blake3::hash(&bytes);
            let buf = Buffer::from_slice_ref(&bytes);
            assert_eq!(decode_block(&buf, digest, &ts).unwrap(), b.rows);
            output(
                &format!("migration_{epoch}_{i}"),
                &bytes,
                &[object::block_batch(&b, &ts).unwrap()],
            );
            assert_eq!(b.promoted.contains(&42), i + epoch as usize == 1);
            restored.extend(b.rows);
        }
        assert_eq!(restored.len(), 200);
        assert_eq!(
            restored
                .iter()
                .filter(|r| r.properties.contains_key(&42))
                .count(),
            9
        );
        snapshot_rows.push(restored);
    }
    assert!(snapshot_rows[0].iter().all(|r| r.start == 0));
    assert!(snapshot_rows[1].iter().all(|r| r.start == 1));
    let cores = BTreeSet::new();
    let s = types();
    let b = plan_blocks(make_rows(4, 0), &cores, 100).unwrap().remove(0);
    let mut promoted = b.clone();
    promoted.promoted.insert(u32::MAX);
    let full = object::block_batch(&promoted, &s).unwrap();
    let clean = object::block_batch(&b, &s).unwrap();
    let mut cols = full.columns().to_vec();
    for name in ["_variant_metadata", "_variant_overflow"] {
        cols[full.schema().index_of(name).unwrap()] = clean.column_by_name(name).unwrap().clone();
    }
    let malicious = RecordBatch::try_new(full.schema(), cols).unwrap();
    let bytes = encode(&[malicious]).unwrap();
    assert!(decode_block(&Buffer::from_slice_ref(&bytes), blake3::hash(&bytes), &s).is_err());
    println!(
        "W2 two snapshots × two 100-row blocks = 400 rows, reversible placement 4/5 → 5/4, physical duplicate rejected"
    );
}
#[test]
fn w3_format_only_explicit_null_empty_and_nested() {
    use parquet_variant::{Variant, VariantBuilder};
    let mut b = VariantBuilder::new();
    let mut ob = b.new_object();
    ob.insert("null", Variant::Null);
    ob.new_object("empty").finish();
    ob.new_list("empty_list").finish();
    let mut list = ob.new_list("nested");
    let mut inner = list.new_object();
    inner.insert("value", "湖");
    inner.finish();
    list.finish();
    ob.finish();
    let (meta, value) = b.finish();
    let input = RecordBatch::try_from_iter(vec![
        (
            "_variant_metadata",
            Arc::new(BinaryArray::from(vec![Some(meta.as_slice())])) as ArrayRef,
        ),
        (
            "_variant_overflow",
            Arc::new(BinaryArray::from(vec![Some(value.as_slice())])) as ArrayRef,
        ),
    ])
    .unwrap();
    let bytes = encode(std::slice::from_ref(&input)).unwrap();
    output("nested_variant", &bytes, std::slice::from_ref(&input));
    let output = project(&Buffer::from_slice_ref(&bytes), blake3::hash(&bytes), &[]).unwrap();
    let get = |i: usize| {
        output[0]
            .column(i)
            .as_any()
            .downcast_ref::<BinaryArray>()
            .unwrap()
            .value(0)
    };
    let v = Variant::try_new(get(0), get(1)).unwrap();
    let o = v.as_object().unwrap();
    assert!(o.get("absent").is_none());
    assert_eq!(o.get("null"), Some(Variant::Null));
    assert_eq!(o.get("empty").unwrap().as_object().unwrap().len(), 0);
    assert_eq!(o.get("empty_list").unwrap().as_list().unwrap().len(), 0);
    assert_eq!(
        o.get("nested")
            .unwrap()
            .as_list()
            .unwrap()
            .get(0)
            .unwrap()
            .as_object()
            .unwrap()
            .get("value")
            .unwrap()
            .as_string(),
        Some("湖")
    );
}
#[test]
fn w3_original_flat_files() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/validation/phase1/sprint12/fixture-review/warm/fixtures");
    for (name, rows, cols) in [("telemetry", 5, 4), ("objects", 4, 17)] {
        let file = load(&fixtures.join(format!("{name}.vortex"))).unwrap();
        let batch = project(&file, blake3::hash(&file), &[]).unwrap().remove(0);
        assert_eq!((batch.num_rows(), batch.num_columns()), (rows, cols));
    }
}
#[test]
fn w3_null_payloads_never_reach_exported_bytes() {
    use arrow_buffer::{NullBuffer, OffsetBuffer, ScalarBuffer};
    let bait = b"SECRET77";
    let nulls = Some(NullBuffer::from(vec![false, true]));
    let secret = i64::from_le_bytes(*bait);
    let numbers = Int64Array::new(ScalarBuffer::from(vec![secret, 42]), nulls.clone());
    let raw = Buffer::from_slice_ref([bait.as_slice(), b"public"].concat());
    let offsets = OffsetBuffer::new(ScalarBuffer::from(vec![0, 8, 14]));
    let text = StringArray::new(offsets.clone(), raw.clone(), nulls.clone());
    let binary = BinaryArray::new(offsets, raw, nulls.clone());
    let field = Arc::new(Field::new("item", DataType::Int64, false));
    let list = ListArray::try_new(
        field,
        OffsetBuffer::new(ScalarBuffer::from(vec![0, 1, 2])),
        Arc::new(Int64Array::from(vec![secret, 42])),
        nulls,
    )
    .unwrap();
    let arrays: Vec<(&str, ArrayRef)> = vec![
        ("number", Arc::new(numbers)),
        ("text", Arc::new(text)),
        ("binary", Arc::new(binary)),
        ("list", Arc::new(list)),
    ];
    let batch = RecordBatch::try_from_iter(arrays).unwrap();
    let file = encode(std::slice::from_ref(&batch)).unwrap();
    assert!(!file.windows(bait.len()).any(|w| w == bait));
    let digest = blake3::hash(&file);
    let decoded = project(&Buffer::from_slice_ref(&file), digest, &[]).unwrap();
    assert_eq!(decoded.as_slice(), std::slice::from_ref(&batch));
    output("null_payload", &file, std::slice::from_ref(&batch));
    println!("W3 null-slot physical secret in fixed, text, binary and list removed from 4/4 paths");
}
