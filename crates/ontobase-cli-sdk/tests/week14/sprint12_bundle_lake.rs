use super::sprint11::{Fixture, Stack};
use super::*;

#[tokio::test]
async fn bundle_lake_reopens_all_publications_after_source_removal() {
    let from = tempfile::tempdir().unwrap();
    let fresh = tempfile::tempdir().unwrap();
    let override_dir =
        std::env::var_os("ONTOBASE_TEST_RESTORED_LAKE_OUTPUT").map(std::path::PathBuf::from);
    let path = override_dir.as_deref().unwrap_or(fresh.path());
    if override_dir.is_some() {
        std::fs::create_dir(path).expect("supply a new directory with an existing parent");
    }
    let (pubs, f) = super::sprint12_lake::write_three(from.path(), true).await;
    let db = LocalStorage::open(path, [PredId::new(STATUS)]).unwrap();
    let name = db.ensure_main(f.version.branch.tenant).unwrap();
    let target = db.branch_version(&name).await.unwrap();
    let limit = BundleLimits {
        max_bytes: 128 << 20,
        max_chunk_bytes: 65536,
        max_objects: 4096,
    };
    let m =
        f.db.storage()
            .export_bundle(&f.version, limit)
            .await
            .unwrap();
    let files = m
        .objects
        .iter()
        .filter(|o| o.kind == BundleObjectKind::LakeFile)
        .count();
    assert!(files > 0);
    let mut skipped = None;
    for o in &m.objects {
        if skipped.is_none() && o.kind == BundleObjectKind::LakeFile {
            skipped = Some(o);
            continue;
        }
        copy(&f, &db, &target, &m, o, limit).await;
    }
    assert!(db.import_bundle(&target, &m, limit).await.is_err());
    assert_eq!(db.branch_version(&name).await.unwrap(), target);
    copy(&f, &db, &target, &m, skipped.unwrap(), limit).await;
    assert_eq!(
        db.import_bundle(&target, &m, limit).await.unwrap().commit,
        f.version.head
    );
    let ctx = f.ctx.clone();
    drop(db);
    drop(f);
    from.close().unwrap();
    let reopened = Fixture::open(Stack::Local, path).await;
    for p in &pubs {
        let mut read = ctx.clone();
        read.snapshot.commit = p.source.head;
        assert_eq!(&reopened.db.inspect_lake(&read).await.unwrap(), p);
    }
    eprintln!(
        "restored_lake_root={}",
        blake3::Hash::from(pubs[2].root).to_hex()
    );
    eprintln!(
        "lake_portable_objects={files} source_removed=true snapshots_reopened=3 withheld_objects=1 publications_on_incomplete=0 differences=0"
    );
}
async fn copy(
    f: &Fixture,
    db: &LocalStorage,
    target: &BranchVersion,
    m: &BundleManifest,
    o: &BundleObject,
    limit: BundleLimits,
) {
    for offset in (0..o.length).step_by(limit.max_chunk_bytes as usize) {
        let bytes =
            f.db.storage()
                .read_bundle_chunk(
                    &m.source,
                    o,
                    offset,
                    (o.length - offset).min(u64::from(limit.max_chunk_bytes)) as u32,
                )
                .await
                .unwrap();
        db.stage_bundle_chunk(
            target,
            m,
            BundleChunk {
                digest: o.digest,
                offset,
                bytes,
            },
            limit,
        )
        .await
        .unwrap();
    }
}
