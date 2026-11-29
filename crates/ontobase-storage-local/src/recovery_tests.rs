use crate::LocalStorage;
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_traits::*;
use std::{future::poll_fn, ops::Bound, path::PathBuf, process::Command, sync::Arc};

use crate::test_common::TestDir;

const CUT: &str = "ONTOBASE_TEST_WAL_CUT";
const DIRECTORY: &str = "ONTOBASE_TEST_WAL_DIRECTORY";

#[test]
fn orphan_after_segment_rename_is_reusable_without_publishing_a_partial_manifest() {
    let segment = ontobase_segment::encode_segment(TenantId(1), &[], &[]).unwrap();
    if std::env::var(CUT).as_deref() == Ok("segment-renamed") {
        let path = PathBuf::from(std::env::var_os(DIRECTORY).unwrap());
        let db = LocalStorage::open(path, []).unwrap();
        block_on(db.import_segment(&segment)).unwrap();
        panic!("segment failpoint not reached");
    }
    let dir = TestDir::new();
    let branch = LocalStorage::open(&dir.path, [])
        .unwrap()
        .ensure_main(TenantId(1))
        .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "recovery_tests::orphan_after_segment_rename_is_reusable_without_publishing_a_partial_manifest",
            "--nocapture",
        ])
        .env(CUT, "segment-renamed")
        .env(DIRECTORY, &dir.path)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(72),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let db = LocalStorage::open(&dir.path, []).unwrap();
    assert!(matches!(
        block_on(db.open_segment(segment.id)),
        Err(Error::NotFound { .. })
    ));
    let state = block_on(db.read_manifest(&branch, None)).unwrap();
    assert!(state.segments.is_empty());
    block_on(db.import_segment(&segment)).unwrap();
    db.verify_segment(segment.id).unwrap();
    block_on(db.commit_manifest(ManifestDelta {
        expected_head: state.commit,
        next: SemanticSnapshot {
            commit: CommitEpoch(1),
            segments: Arc::from([segment.id]),
            ..state
        },
    }))
    .unwrap();
}

pub(super) fn crash_at(point: &str) {
    if std::env::var(CUT).as_deref() == Ok(point) && std::env::var_os(DIRECTORY).is_some() {
        // Skip all destructors, in particular Fjall's graceful shutdown.
        std::process::exit(if point == "before" { 71 } else { 72 });
    }
}

fn mutation(seq: u64, tenant: TenantId) -> WriteBatch {
    let field = PredId::new(7);
    let node = |n| NodeId::Entity(EntityId::new(1, n).unwrap());
    let id = PropsRef(seq);
    WriteBatch {
        properties: vec![PropertyBlock {
            id,
            fields: [(field, Bytes::copy_from_slice(&seq.to_be_bytes()))].into(),
        }],
        changes: vec![FactChange {
            kind: ChangeKind::Insert,
            fact: FactRecord {
                handle: FactHandle {
                    id: FactId::new(1, seq).unwrap(),
                    tenant,
                    namespace: "wal".into(),
                    kind: FactKind::Stated,
                    trust: TrustTier::UserDirect,
                    policy_tags: Arc::default(),
                },
                subject: node(seq),
                predicate: field,
                object: EncodedValue::node(node(1)),
                valid: ValidInterval::new(TimestampNs(0), None).unwrap(),
                confidence: Confidence::from_bits(0x3c00).unwrap(),
                props_ref: Some(id),
            },
        }],
    }
}

// Invoked by the parent test via the same test executable.
#[test]
fn wal_writer_subprocess() {
    let Some(path) = std::env::var_os(DIRECTORY) else {
        return;
    };
    let store = LocalStorage::open(PathBuf::from(path), [PredId::new(7)]).unwrap();
    let branch = store.ensure_main(TenantId(1)).unwrap();
    let opts = WriteOptions {
        branch: branch.clone(),
        expected_head: Some(CommitEpoch(1)),
    };
    let batch = mutation(2, branch.tenant);
    let fact = batch.changes[0].fact.clone();
    let media = MediaBatch {
        nodes: vec![(fact.subject, true)],
        fields: vec![
            FieldChange {
                fact: fact.clone(),
                model_id: 0,
                format: FieldFormat::Text,
                value: Some(FieldValue::Text("durable document".into())),
            },
            FieldChange {
                fact,
                model_id: 1,
                format: FieldFormat::Dense {
                    dim: 2,
                    bit_width: 3,
                    metric: VectorMetric::SquaredL2,
                },
                value: Some(FieldValue::Dense(Arc::from([1.0, -1.0]))),
            },
        ],
    };
    block_on(store.apply_multimodal(batch, media, opts)).unwrap();
    panic!("child did not reach the requested failpoint");
}

async fn verify(store: &LocalStorage, view: SnapshotView, expected: u64) {
    let media = store.media_delta(&view, CommitEpoch(0)).await.unwrap();
    if expected == 2 {
        assert_eq!(
            media.nodes,
            [(NodeId::Entity(EntityId::new(1, 2).unwrap()), true)]
        );
        assert_eq!(media.fields.len(), 2);
        assert_eq!(
            media.fields[0].value,
            Some(FieldValue::Text("durable document".into()))
        );
        assert_eq!(
            media.fields[1].value,
            Some(FieldValue::Dense(Arc::from([1.0, -1.0])))
        );
    } else {
        assert!(media.nodes.is_empty() && media.fields.is_empty());
    }
    let predicate = PredId::new(7);
    let object = EncodedValue::node(NodeId::Entity(EntityId::new(1, 1).unwrap()));
    let streams = [
        store
            .scan_spo(
                SpoRange {
                    start: Bound::Unbounded,
                    end: Bound::Unbounded,
                },
                view.clone(),
            )
            .await
            .unwrap(),
        store
            .scan_pos(
                PosRange {
                    kind: FactKind::Stated,
                    predicate,
                    start: Bound::Unbounded,
                    end: Bound::Unbounded,
                },
                view.clone(),
            )
            .await
            .unwrap(),
        store
            .scan_osp(
                OspRange {
                    kind: FactKind::Stated,
                    object,
                    start: Bound::Unbounded,
                    end: Bound::Unbounded,
                },
                view.clone(),
            )
            .await
            .unwrap(),
    ];
    for mut rows in streams {
        let mut ids = Vec::new();
        while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
            let row = row.unwrap();
            ids.push((row.committed_at.0, row.fact.props_ref.unwrap().0));
        }
        assert_eq!(ids, (1..=expected).map(|n| (n, n)).collect::<Vec<_>>());
    }
    assert_eq!(
        store
            .l0_delta_overlay(view.clone())
            .await
            .unwrap()
            .changes
            .len() as u64,
        expected
    );
    for n in 1..=expected {
        assert_eq!(
            store
                .read_property(PropsRef(n), predicate, view.clone())
                .await
                .unwrap()
                .unwrap()
                .as_ref(),
            n.to_be_bytes()
        );
    }
    if expected == 1 {
        assert!(matches!(
            store.read_property(PropsRef(2), predicate, view).await,
            Err(Error::NotFound { .. })
        ));
    }
}

#[test]
fn wal_crash_restart_before_and_after_sync_recovers_atomic_head_indexes_props_and_l0() {
    for (point, status, expected) in [("before", 71, 1), ("after", 72, 2)] {
        let dir = TestDir::new();
        let branch = {
            let store = LocalStorage::open(&dir.path, [PredId::new(7)]).unwrap();
            let branch = store.ensure_main(TenantId(1)).unwrap();
            block_on(store.apply_batch(
                mutation(1, branch.tenant),
                WriteOptions {
                    branch: branch.clone(),
                    expected_head: Some(CommitEpoch(0)),
                },
            ))
            .unwrap();
            branch
        };
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "recovery_tests::wal_writer_subprocess",
                "--nocapture",
            ])
            .env(CUT, point)
            .env(DIRECTORY, &dir.path)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(status),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        for _ in 0..2 {
            let store = LocalStorage::open(&dir.path, [PredId::new(7)]).unwrap();
            assert_eq!(
                block_on(store.read_manifest(&branch, None)).unwrap().commit,
                CommitEpoch(expected)
            );
            for epoch in 1..=expected {
                block_on(verify(
                    &store,
                    SnapshotView {
                        branch: branch.clone(),
                        commit: CommitEpoch(epoch),
                        valid_at: None,
                    },
                    epoch,
                ));
            }
        }
    }
}
