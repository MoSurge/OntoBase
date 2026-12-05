use super::*;
use futures_executor::block_on;
use std::{collections::BTreeMap, process::Command, time::Duration};

pub(super) fn interrupt(stage: &str) {
    if std::env::var("ONTOBASE_TEST_LAKE_CRASH").as_deref() == Ok(stage) {
        std::process::exit(86);
    }
}
fn projection(source: BranchVersion) -> LakeProjection {
    LakeProjection {
        source,
        control: ActionControl::new(Duration::from_secs(30)),
        domain: [4; 32],
        rules: [5; 32],
        facts: vec![],
        strings: BTreeMap::new(),
        columns: BTreeMap::new(),
        core: Default::default(),
        max_bytes: 8 << 20,
    }
}
#[test]
fn subprocess_writer() {
    let Some(path) = std::env::var_os("ONTOBASE_TEST_LAKE_CRASH_DB") else {
        return;
    };
    let store = LocalStorage::open(path, []).unwrap();
    let name = store.ensure_main(TenantId(3)).unwrap();
    let version = block_on(store.branch_version(&name)).unwrap();
    let _receipt = store.publish_projection(projection(version)).unwrap();
}
#[test]
fn interrupted_publication_restores_exactly_one_set() {
    for stage in ["between-tables", "before-cas", "after-cas"] {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStorage::open(dir.path(), []).unwrap();
        let name = store.ensure_main(TenantId(3)).unwrap();
        let v = block_on(store.branch_version(&name)).unwrap();
        store
            .commit_entailed(
                &name,
                None,
                EntailedCheckpoint {
                    epoch: v.head,
                    schema: v.schema,
                    rules: [5; 32],
                    recovery: Bytes::from_static(b"recovery"),
                },
                &[],
            )
            .unwrap();
        drop(store);
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "lake::tests::subprocess_writer", "--nocapture"])
            .env("ONTOBASE_TEST_LAKE_CRASH_DB", dir.path())
            .env("ONTOBASE_TEST_LAKE_CRASH", stage)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(86));
        let store = LocalStorage::open(dir.path(), []).unwrap();
        let state = block_on(store.read_manifest(&name, None)).unwrap();
        assert_eq!(state.lake.is_some(), stage == "after-cas");
        let prior = store.inspect_projection(&v, [4; 32]).ok();
        assert_eq!(prior.is_some(), stage == "after-cas");
        let recovered = store.publish_projection(projection(v.clone())).unwrap();
        if let Some(old) = prior {
            assert_eq!(old, recovered);
        }
        let files = store.lake_files(&recovered.root).unwrap();
        let dest = tempfile::tempdir().unwrap();
        let target = LocalStorage::open(dest.path(), []).unwrap();
        target.install_lake_files(&recovered.root, &files).unwrap();
        assert_eq!(target.lake_files(&recovered.root).unwrap(), files);
        let scoped = store.lake_directory(&recovered).unwrap();
        let puffin = scoped.join(format!(
            "facts_stated/metadata/{}.puffin",
            recovered.snapshots.stated_facts
        ));
        fs::write(puffin, b"corrupt").unwrap();
        assert!(
            store
                .lake_might_match(
                    &recovered,
                    "facts_stated",
                    3,
                    None,
                    &crate::warm::shred::WarmValue::I64(10)
                )
                .unwrap()
        );
        assert!(store.inspect_projection(&v, [4; 32]).is_err());
        println!(
            "crash={stage} child_exit=86 restored_whole_generation=1 relocated_sets=1 corrupt_sidecar_rejected=1"
        );
    }
}
#[test]
fn parquet_rejects_double_occupancy_and_keeps_null_distinct() {
    use super::data::{Field, Kind};
    use crate::warm::shred::WarmValue as V;
    let fields = vec![
        Field::new(5, "_variant_overflow", Kind::Variant, true),
        Field::new(
            2048,
            "p_ffffffff",
            Kind::List(2049, Box::new(Kind::Decimal(18))),
            false,
        ),
    ];
    let schema = json!({"fields":fields.iter().map(Field::iceberg).collect::<Vec<_>>()});
    let decimal = V::Decimal {
        scaled: 10i128.pow(38) - 1,
        scale: 18,
    };
    let tail = V::Object(BTreeMap::from([(
        "p_ffffffff".into(),
        V::List(vec![decimal.clone(), V::Null]),
    )]));
    let rows = vec![
        vec![V::Object(BTreeMap::new()), V::List(vec![decimal.clone()])],
        vec![tail.clone(), V::Null],
    ];
    data::verify_rows(
        data::parquet(&fields, &rows).unwrap().into(),
        &schema,
        2,
        true,
    )
    .unwrap();
    let malformed = data::parquet(&fields, &[vec![tail, V::List(vec![decimal])]]).unwrap();
    assert!(data::verify_rows(malformed.into(), &schema, 1, true).is_err());
}

#[test]
fn concurrent_publishers_and_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
    let name = store.ensure_main(TenantId(3)).unwrap();
    let v = block_on(store.branch_version(&name)).unwrap();
    store
        .commit_entailed(
            &name,
            None,
            EntailedCheckpoint {
                epoch: v.head,
                schema: v.schema,
                rules: [5; 32],
                recovery: Bytes::from_static(b"recovery"),
            },
            &[],
        )
        .unwrap();
    let p = projection(v.clone());
    p.control.cancel();
    assert!(store.publish_projection(p).is_err());
    assert!(store.inspect_projection(&v, [4; 32]).is_err());
    let sync = Arc::new(std::sync::Barrier::new(4));
    let contenders = (0..4)
        .map(|_| {
            let store = store.clone();
            let v = v.clone();
            let gate = sync.clone();
            std::thread::spawn(move || {
                gate.wait();
                store.publish_projection(projection(v)).unwrap()
            })
        })
        .collect::<Vec<_>>();
    let outcomes = contenders
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect::<Vec<_>>();
    assert!(outcomes.iter().all(|pubn| pubn == &outcomes[0]));
    assert_eq!(store.lake_publications.len().unwrap(), 1);
    println!("concurrent_publishers=4 committed_receipts=1 cancelled_before_publication=1");
}
