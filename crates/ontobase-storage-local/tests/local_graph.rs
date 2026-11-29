mod common;

use std::future::poll_fn;
use std::ops::Bound;
use std::sync::{Arc, Barrier};
use std::thread;

use common::TestDir;
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;

fn edge(branch: &BranchName, object: u64, kind: ChangeKind, end: Option<i64>) -> FactChange {
    let route = branch.tenant.0;
    FactChange {
        kind,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(route, object).unwrap(),
                tenant: branch.tenant,
                namespace: "local-graph".into(),
                kind: FactKind::Stated,
                trust: TrustTier::SystemVerified,
                policy_tags: Arc::default(),
            },
            subject: NodeId::Entity(EntityId::new(route, 1).unwrap()),
            predicate: PredId::new(27),
            object: EncodedValue::node(NodeId::Entity(EntityId::new(route, object).unwrap())),
            valid: ValidInterval::new(TimestampNs(10), end.map(TimestampNs)).unwrap(),
            confidence: Confidence::from_bits(0x3c00).unwrap(),
            props_ref: None,
        },
    }
}

async fn write(
    db: &LocalStorage,
    branch: &BranchName,
    expected: u64,
    change: FactChange,
) -> Result<CommitEpoch> {
    db.apply_batch(
        WriteBatch {
            changes: vec![change],
            properties: vec![],
        },
        WriteOptions {
            branch: branch.clone(),
            expected_head: Some(CommitEpoch(expected)),
        },
    )
    .await
}

async fn overlay(
    db: &LocalStorage,
    branch: &BranchName,
    epoch: u64,
    t: Option<i64>,
) -> Arc<DeltaAdjacencyView> {
    db.l0_delta_overlay(SnapshotView {
        branch: branch.clone(),
        commit: CommitEpoch(epoch),
        valid_at: t.map(TimestampNs),
    })
    .await
    .unwrap()
}

#[test]
fn hot_insert_then_retract_keeps_the_earlier_view() {
    let dir = TestDir::new();
    block_on(async {
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let branch = db.ensure_main(TenantId(1)).unwrap();
        let original = edge(&branch, 2, ChangeKind::Insert, None);
        let object = NodeId::Entity(EntityId::new(branch.tenant.0, 2).unwrap());
        write(&db, &branch, 0, original.clone()).await.unwrap();
        let pinned = overlay(&db, &branch, 1, Some(10)).await;
        let removed = FactChange {
            kind: ChangeKind::Retract,
            ..original
        };
        write(&db, &branch, 1, removed).await.unwrap();
        assert!(overlay(&db, &branch, 2, Some(10)).await.changes.is_empty());
        for prior in [pinned, overlay(&db, &branch, 1, Some(10)).await] {
            assert_eq!(prior.changes.len(), 1);
            assert_eq!(prior.changes[0].kind, ChangeKind::Insert);
            assert_eq!(prior.changes[0].object, object);
        }
    });
}

async fn assert_sealed_history(db: &LocalStorage, branch: &BranchName) {
    let before_seal = overlay(db, branch, 1, Some(20)).await;
    assert_eq!(before_seal.changes.len(), 1);
    assert_eq!(before_seal.changes[0].kind, ChangeKind::Insert);
    assert!(overlay(db, branch, 2, Some(20)).await.changes.is_empty());
    let at_end = overlay(db, branch, 3, Some(20)).await;
    assert_eq!(at_end.changes.len(), 1);
    assert_eq!(at_end.changes[0].kind, ChangeKind::Retract);
    assert_eq!(at_end.changes[0].valid.end(), None);
    assert!(overlay(db, branch, 3, Some(9)).await.changes.is_empty());
    let history = overlay(db, branch, 3, None).await;
    // Start with the sealed interval and apply each delta as a segment reader would.
    let mut intervals = std::collections::BTreeSet::from([(TimestampNs(10), None)]);
    for delta in history.changes.iter() {
        let interval = (delta.valid.start(), delta.valid.end());
        match delta.kind {
            ChangeKind::Insert => {
                intervals.insert(interval);
            }
            ChangeKind::Retract => {
                intervals.remove(&interval);
            }
        }
    }
    assert_eq!(
        intervals.into_iter().collect::<Vec<_>>(),
        [(TimestampNs(10), Some(TimestampNs(20)))]
    );
}

#[test]
fn shortening_a_sealed_interval_masks_its_old_edge_and_survives_reopen() {
    let dir = TestDir::new();
    block_on(async {
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let branch = db.ensure_main(TenantId(4)).unwrap();
        write(&db, &branch, 0, edge(&branch, 2, ChangeKind::Insert, None))
            .await
            .unwrap();
        let contents = Bytes::from_static(b"sealed edges fixture");
        let segment = db.put_segment(2, contents.clone()).unwrap();
        let catalog: &dyn CatalogControlPlane = &db;
        let mut next = catalog
            .read_manifest(&branch, Some(CommitEpoch(1)))
            .await
            .unwrap();
        next.commit = CommitEpoch(2);
        next.segment_checkpoint = CommitEpoch(1);
        next.segments = Arc::from([segment]);
        db.commit_manifest(ManifestDelta {
            expected_head: CommitEpoch(1),
            next,
        })
        .await
        .unwrap();
        write(
            &db,
            &branch,
            2,
            edge(&branch, 2, ChangeKind::Insert, Some(20)),
        )
        .await
        .unwrap();
        assert_sealed_history(&db, &branch).await;
        // Restore precisely the interval and fact identity that were sealed at epoch 1.
        write(&db, &branch, 3, edge(&branch, 2, ChangeKind::Insert, None))
            .await
            .unwrap();
        for at in [None, Some(10), Some(20)] {
            assert!(overlay(&db, &branch, 4, at).await.changes.is_empty());
        }
        drop(db);

        let db = LocalStorage::open(&dir.path, []).unwrap();
        assert_eq!(db.open_segment(segment).await.unwrap().contents, contents);
        assert_eq!(
            db.read_manifest(&branch, Some(CommitEpoch(3)))
                .await
                .unwrap()
                .segment_checkpoint,
            CommitEpoch(1)
        );
        assert_sealed_history(&db, &branch).await;
        for at in [None, Some(10), Some(20)] {
            assert!(overlay(&db, &branch, 4, at).await.changes.is_empty());
        }
    });
}

#[test]
fn directory_lock_waits_for_the_last_fact_stream() {
    let dir = TestDir::new();
    block_on(async {
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let branch = db.ensure_main(TenantId(1)).unwrap();
        let inserted = edge(&branch, 2, ChangeKind::Insert, None);
        let expected_id = inserted.fact.handle.id;
        let head = write(&db, &branch, 0, inserted).await.unwrap();
        let mut rows = db
            .scan_spo(
                SpoRange {
                    start: Bound::Unbounded,
                    end: Bound::Unbounded,
                },
                SnapshotView {
                    branch: branch.clone(),
                    commit: head,
                    valid_at: None,
                },
            )
            .await
            .unwrap();
        assert!(LocalStorage::open(&dir.path, []).is_err());
        drop(db);
        assert!(LocalStorage::open(&dir.path, []).is_err());
        let row = poll_fn(|cx| rows.as_mut().poll_next(cx))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.fact.handle.id, expected_id);
        drop(rows);
        let reopened = LocalStorage::open(&dir.path, []).unwrap();
        assert_eq!(
            reopened.read_manifest(&branch, None).await.unwrap().commit,
            head
        );
    });
}

#[test]
fn only_the_winner_of_a_concurrent_head_check_publishes_edges() {
    let dir = TestDir::new();
    let db = LocalStorage::open(&dir.path, []).unwrap();
    let branch = db.ensure_main(TenantId(2)).unwrap();
    let gate = Barrier::new(3);
    let race = |object| {
        let change = edge(&branch, object, ChangeKind::Insert, None);
        gate.wait();
        block_on(write(&db, &branch, 0, change))
    };
    let results = thread::scope(|scope| {
        let first = scope.spawn(|| race(10));
        let second = scope.spawn(|| race(11));
        gate.wait();
        [first.join().unwrap(), second.join().unwrap()]
    });
    let mut winners = Vec::new();
    for (object, result) in [10, 11].into_iter().zip(results) {
        match result {
            Ok(CommitEpoch(1)) => winners.push(NodeId::Entity(
                EntityId::new(branch.tenant.0, object).unwrap(),
            )),
            Err(Error::Conflict {
                expected: CommitEpoch(0),
                actual: CommitEpoch(1),
            }) => {}
            other => panic!("unexpected head-check result {other:?}"),
        }
    }
    let result = block_on(overlay(&db, &branch, 1, None));
    assert_eq!(winners.len(), 1);
    assert_eq!(result.changes.len(), 1);
    assert_eq!(result.changes[0].object, winners[0]);
}
