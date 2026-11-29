mod common;

use std::{future::poll_fn, ops::Bound, sync::Arc};

use common::TestDir;
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;

fn change(
    tenant: TenantId,
    sequence: u64,
    start: i64,
    end: Option<i64>,
    kind: ChangeKind,
) -> FactChange {
    FactChange {
        kind,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(0, sequence).unwrap(),
                tenant,
                namespace: "finance".into(),
                kind: FactKind::Stated,
                trust: TrustTier::ExternalUntrusted,
                policy_tags: Arc::new(PolicyTagSet::from(["a".into(), "z".into()])),
            },
            subject: NodeId::Entity(EntityId::new(0, sequence).unwrap()),
            predicate: PredId::new(0x01020304),
            object: EncodedValue::int64(-15),
            valid: ValidInterval::new(TimestampNs(start), end.map(TimestampNs)).unwrap(),
            confidence: Confidence::from_bits(0x3800).unwrap(),
            props_ref: None,
        },
    }
}

async fn apply(store: &LocalStorage, branch: &BranchName, changes: Vec<FactChange>) -> CommitEpoch {
    store
        .apply_batch(
            WriteBatch {
                changes,
                ..Default::default()
            },
            WriteOptions {
                branch: branch.clone(),
                expected_head: None,
            },
        )
        .await
        .unwrap()
}

/// Read the very same tuple through all physical paths, including both endpoints.
async fn assert_history(
    store: &LocalStorage,
    branch: &BranchName,
    seq: u64,
    epoch: CommitEpoch,
    valid_at: Option<i64>,
    expected: &[(i64, Option<i64>, u64)],
) {
    let fact = change(branch.tenant, seq, 0, None, ChangeKind::Insert).fact;
    let key = SpoKey {
        kind: fact.handle.kind,
        subject: fact.subject,
        predicate: fact.predicate,
        object: fact.object,
    };
    let pos = Bound::Included((fact.object, fact.subject));
    let osp = Bound::Included((fact.subject, fact.predicate));
    let snap = SnapshotView {
        branch: branch.clone(),
        commit: epoch,
        valid_at: valid_at.map(TimestampNs),
    };
    let streams = [
        store
            .scan_spo(
                SpoRange {
                    start: Bound::Included(key.clone()),
                    end: Bound::Included(key),
                },
                snap.clone(),
            )
            .await
            .unwrap(),
        store
            .scan_pos(
                PosRange {
                    kind: fact.handle.kind,
                    predicate: fact.predicate,
                    start: pos,
                    end: pos,
                },
                snap.clone(),
            )
            .await
            .unwrap(),
        store
            .scan_osp(
                OspRange {
                    kind: fact.handle.kind,
                    object: fact.object,
                    start: osp,
                    end: osp,
                },
                snap,
            )
            .await
            .unwrap(),
    ];
    for mut stream in streams {
        let mut seen = Vec::new();
        while let Some(row) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            let row = row.unwrap();
            assert_eq!(row.fact.handle.tenant, branch.tenant);
            assert_eq!(row.fact.handle.id, fact.handle.id);
            assert_eq!(row.fact.handle.policy_tags, fact.handle.policy_tags);
            assert_eq!(row.fact.handle.namespace, fact.handle.namespace);
            assert_eq!(row.fact.handle.trust, fact.handle.trust);
            assert_eq!(row.fact.confidence, fact.confidence);
            seen.push((
                row.fact.valid.start().0,
                row.fact.valid.end().map(|t| t.0),
                row.committed_at.0,
            ));
        }
        assert_eq!(seen, expected);
    }
}

#[test]
fn bitemporal_all_indexes_choose_latest_visible_version_per_valid_start() {
    block_on(async {
        let dir = TestDir::new();
        let store = LocalStorage::open(&dir.path, [PredId::new(0x01020304)]).unwrap();
        let main = store.ensure_main(TenantId(8)).unwrap();
        let (t1, t2, t3) = (-7, 0, 13);
        let row = |seq, start, end, op| change(main.tenant, seq, start, end, op);
        for (n, mutation) in [
            row(1, t1, None, ChangeKind::Insert),
            row(2, -1, None, ChangeKind::Insert),
            row(2, -1, Some(1), ChangeKind::Insert),
            row(2, -1, Some(1), ChangeKind::Retract),
            row(1, t1, Some(t2), ChangeKind::Insert),
            row(1, t3, None, ChangeKind::Insert),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                apply(&store, &main, vec![mutation]).await,
                CommitEpoch(n as u64 + 1)
            );
        }
        assert_history(
            &store,
            &main,
            1,
            CommitEpoch(6),
            Some(t1),
            &[(t1, Some(t2), 5)],
        )
        .await;
        assert_history(
            &store,
            &main,
            1,
            CommitEpoch(6),
            None,
            &[(t3, None, 6), (t1, Some(t2), 5)],
        )
        .await;
        assert_history(&store, &main, 1, CommitEpoch(4), Some(t2), &[(t1, None, 1)]).await;
        assert_history(&store, &main, 1, CommitEpoch(6), Some(t2), &[]).await;
        let after = apply(&store, &main, vec![row(1, t3, None, ChangeKind::Retract)]).await;
        assert_history(&store, &main, 1, after, None, &[(t1, Some(t2), 5)]).await;
        assert_history(
            &store,
            &main,
            1,
            CommitEpoch(6),
            Some(i64::MAX),
            &[(t3, None, 6)],
        )
        .await;

        let view = SnapshotView {
            branch: main,
            commit: after,
            valid_at: None,
        };
        let disabled = store
            .scan_pos(
                PosRange {
                    kind: FactKind::Stated,
                    predicate: PredId::new(4),
                    start: Bound::Unbounded,
                    end: Bound::Unbounded,
                },
                view,
            )
            .await;
        assert!(
            matches!(disabled, Err(Error::PosIndexDisabled{predicate}) if predicate == PredId::new(4))
        );
    });
}

#[test]
fn tenant_and_branch_isolation_in_all_indexes() {
    block_on(async {
        let dir = TestDir::new();
        let store = LocalStorage::open(&dir.path, [PredId::new(0x01020304)]).unwrap();
        let main = store.ensure_main(TenantId(2)).unwrap();
        let other = store.ensure_main(TenantId(3)).unwrap();
        let base = apply(
            &store,
            &main,
            vec![change(main.tenant, 1, 0, None, ChangeKind::Insert)],
        )
        .await;
        let side = BranchName {
            tenant: main.tenant,
            name: "review".into(),
        };
        store.create_branch(&main, &side).await.unwrap();
        let head = apply(
            &store,
            &side,
            vec![change(side.tenant, 1, 0, Some(8), ChangeKind::Insert)],
        )
        .await;
        let foreign = apply(
            &store,
            &other,
            vec![change(other.tenant, 1, -11, None, ChangeKind::Insert)],
        )
        .await;
        assert_history(&store, &main, 1, base, None, &[(0, None, base.0)]).await;
        assert_history(&store, &side, 1, head, None, &[(0, Some(8), head.0)]).await;
        assert_history(&store, &other, 1, foreign, None, &[(-11, None, foreign.0)]).await;
        assert_history(&store, &side, 1, base, None, &[(0, None, base.0)]).await;
        let rejected = store
            .apply_batch(
                WriteBatch {
                    changes: vec![change(other.tenant, 1, 2, None, ChangeKind::Insert)],
                    ..Default::default()
                },
                WriteOptions {
                    branch: main,
                    expected_head: Some(base),
                },
            )
            .await;
        assert!(rejected.is_err());
    });
}

#[test]
fn secondary_tuple_bounds_exclude_all_versions_of_an_endpoint() {
    block_on(async {
        let dir = TestDir::new();
        let store = LocalStorage::open(&dir.path, [PredId::new(0x01020304)]).unwrap();
        let main = store.ensure_main(TenantId(2)).unwrap();
        let edits: Vec<_> = (1..=3)
            .map(|id| change(main.tenant, id, -10, None, ChangeKind::Insert))
            .collect();
        let first = edits[0].fact.clone();
        let last = edits[2].fact.clone();
        apply(&store, &main, edits).await;
        let commit = apply(
            &store,
            &main,
            vec![change(main.tenant, 1, 10, None, ChangeKind::Insert)],
        )
        .await;
        let view = SnapshotView {
            branch: main,
            commit,
            valid_at: None,
        };
        let pos = PosRange {
            kind: first.handle.kind,
            predicate: first.predicate,
            start: Bound::Excluded((first.object, first.subject)),
            end: Bound::Excluded((last.object, last.subject)),
        };
        let osp = OspRange {
            kind: first.handle.kind,
            object: first.object,
            start: Bound::Excluded((first.subject, first.predicate)),
            end: Bound::Excluded((last.subject, last.predicate)),
        };
        for mut stream in [
            store.scan_pos(pos, view.clone()).await.unwrap(),
            store.scan_osp(osp, view).await.unwrap(),
        ] {
            let row = poll_fn(|cx| stream.as_mut().poll_next(cx))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.fact.handle.id, FactId::new(0, 2).unwrap());
            assert!(poll_fn(|cx| stream.as_mut().poll_next(cx)).await.is_none());
        }
    });
}

#[test]
fn streaming_scan_keeps_its_snapshot_and_one_version_per_group() {
    block_on(async {
        let dir = TestDir::new();
        let store = LocalStorage::open(&dir.path, []).unwrap();
        let main = store.ensure_main(TenantId(8)).unwrap();
        let mut changes = Vec::new();
        for id in 1..=80 {
            changes.push(change(main.tenant, id, 0, None, ChangeKind::Insert));
        }
        apply(&store, &main, changes).await;
        let head = apply(
            &store,
            &main,
            vec![change(main.tenant, 64, 0, Some(2), ChangeKind::Insert)],
        )
        .await;
        let mut rows = store
            .scan_spo(
                SpoRange {
                    start: Bound::Unbounded,
                    end: Bound::Unbounded,
                },
                SnapshotView {
                    branch: main.clone(),
                    commit: head,
                    valid_at: None,
                },
            )
            .await
            .unwrap();
        for seq in 1..=80 {
            let row = poll_fn(|cx| rows.as_mut().poll_next(cx))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.fact.handle.id.sequence(), seq);
            assert_eq!(row.fact.valid.end(), (seq == 64).then_some(TimestampNs(2)));
            if seq == 1 {
                apply(
                    &store,
                    &main,
                    vec![change(main.tenant, 80, 0, None, ChangeKind::Retract)],
                )
                .await;
            }
        }
        assert!(poll_fn(|cx| rows.as_mut().poll_next(cx)).await.is_none());
    });
}

#[test]
fn repeated_interval_in_one_batch_keeps_last_change_after_restart() {
    block_on(async {
        let dir = TestDir::new();
        let open = || LocalStorage::open(&dir.path, [PredId::new(0x01020304)]).unwrap();
        let store = open();
        let main = store.ensure_main(TenantId(9)).unwrap();
        let epoch = apply(
            &store,
            &main,
            vec![
                change(main.tenant, 1, -5, None, ChangeKind::Insert),
                change(main.tenant, 2, -5, None, ChangeKind::Retract),
                change(main.tenant, 1, -5, None, ChangeKind::Retract),
                change(main.tenant, 2, -5, Some(9), ChangeKind::Insert),
            ],
        )
        .await;
        assert_history(&store, &main, 1, epoch, None, &[]).await;
        assert_history(&store, &main, 2, epoch, None, &[(-5, Some(9), epoch.0)]).await;
        drop(store);
        let reopened = open();
        assert_history(&reopened, &main, 1, epoch, None, &[]).await;
        assert_history(&reopened, &main, 2, epoch, None, &[(-5, Some(9), epoch.0)]).await;
    });
}
