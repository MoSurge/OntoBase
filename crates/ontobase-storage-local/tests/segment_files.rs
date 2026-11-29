mod common;
use common::TestDir;
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_segment::encode_segment;
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;
use std::{
    fs,
    io::{Seek, SeekFrom, Write},
    time::Instant,
};

fn node(i: u64) -> NodeId {
    NodeId::Entity(EntityId::new(0, i).unwrap())
}

#[test]
fn immutable_file_checks_directory_on_open_and_payload_at_verify() {
    let dir = TestDir::new();
    let db = LocalStorage::open(&dir.path, []).unwrap();
    let seg = encode_segment(TenantId(1), &[(node(1), true)], &[]).unwrap();
    block_on(db.import_segment(&seg)).unwrap();
    block_on(db.import_segment(&seg)).unwrap();
    let path = dir.path.join("segments").join(format!(
        "{}.oseg",
        blake3::Hash::from_bytes(seg.id.0).to_hex()
    ));
    assert_eq!(fs::read(&path).unwrap(), seg.contents);
    let first_payload = u64::from_be_bytes(seg.contents[72..80].try_into().unwrap());
    // Change a payload byte without touching header, directory or file length.
    let mut file = fs::File::options().write(true).open(&path).unwrap();
    file.seek(SeekFrom::Start(first_payload)).unwrap();
    file.write_all(&[0xff]).unwrap();
    file.sync_all().unwrap();
    drop(file);
    assert!(block_on(db.open_segment(seg.id)).is_ok());
    assert!(db.verify_segment(seg.id).is_err());
    assert!(block_on(db.import_segment(&seg)).is_err());
    fs::write(&path, &seg.contents).unwrap();
    assert!(db.verify_segment(seg.id).is_ok());
    let mut bad = seg.contents.to_vec();
    bad[32] ^= 1;
    fs::write(&path, &bad).unwrap();
    assert!(block_on(db.open_segment(seg.id)).is_err());
    assert!(
        block_on(db.import_segment(&UnifiedSegment {
            contents: Bytes::from(bad),
            ..seg
        }))
        .is_err()
    );
}

#[test]
fn first_open_after_restart_reads_only_metadata_and_rejects_foreign_tenant() {
    let dir = TestDir::new();
    let ids = {
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let mut ids = Vec::new();
        for s in 0..16 {
            let nodes = (0..1024)
                .map(|n| (node(s * 1024 + n), true))
                .collect::<Vec<_>>();
            let seg = encode_segment(TenantId(1), &nodes, &[]).unwrap();
            block_on(db.import_segment(&seg)).unwrap();
            ids.push(seg.id);
        }
        ids
    };
    let db = LocalStorage::open(&dir.path, []).unwrap();
    let mut timings = Vec::new();
    for &id in &ids {
        let start = Instant::now();
        let seg = block_on(db.open_segment(id)).unwrap();
        timings.push(start.elapsed());
        assert_eq!(seg.node_count, 1024);
    }
    timings.sort();
    eprintln!(
        "first open after database restart (OS cache uncontrolled), n=16: median={:?}, max={:?}",
        timings[8], timings[15]
    );
    let branch = db.ensure_main(TenantId(2)).unwrap();
    let mut next = block_on(db.read_manifest(&branch, None)).unwrap();
    next.commit = CommitEpoch(1);
    next.segments = ids.into();
    assert!(matches!(
        block_on(db.commit_manifest(ManifestDelta {
            expected_head: CommitEpoch(0),
            next
        })),
        Err(Error::PermissionDenied)
    ));
}

#[test]
#[ignore = "large OSEG cold-open measurement; run locally in release mode"]
fn open_large_segment_after_database_restart() {
    let dir = TestDir::new();
    let (id, bytes) = {
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let nodes = (0..2_700_000).map(|i| (node(i), true)).collect::<Vec<_>>();
        let segment = encode_segment(TenantId(1), &nodes, &[]).unwrap();
        block_on(db.import_segment(&segment)).unwrap();
        (segment.id, segment.contents.len())
    };
    assert!(bytes >= 100 * 1024 * 1024);
    let mut times = Vec::new();
    for _ in 0..16 {
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let start = Instant::now();
        let segment = block_on(db.open_segment(id)).unwrap();
        times.push(start.elapsed());
        assert_eq!(segment.node_count, 2_700_000);
    }
    let first = times[0];
    times.sort();
    eprintln!(
        "{bytes} OSEG bytes, 16 database restarts (OS cache uncontrolled), first={first:?}, median={:?}, max={:?}",
        times[8], times[15]
    );
}
