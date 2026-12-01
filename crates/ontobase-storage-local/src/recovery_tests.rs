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

fn action_request(branch: BranchName) -> ActionCommit {
    ActionCommit {
        writes: mutation(1, branch.tenant),
        key: ActionReceiptKey {
            branch,
            principal: "caller".into(),
            namespace: "wal".into(),
            action: "register".into(),
            key: "42".into(),
        },
        request_hash: [3; 32],
        expected_head: CommitEpoch(0),
        output: Bytes::from_static(b"accepted"),
        control: ActionControl::new(std::time::Duration::from_secs(30)),
    }
}

#[test]
fn action_cannot_rebind_a_retired_stated_id_or_an_inferred_id_after_fork_and_restart() {
    for legacy in [false, true] {
        let dir = TestDir::new();
        let store = LocalStorage::open(&dir.path, [PredId::new(7)]).unwrap();
        let fork = block_on(async {
            let branch = store.ensure_main(TenantId(1)).unwrap();
            let opts = WriteOptions {
                branch: branch.clone(),
                expected_head: None,
            };
            let old = mutation(1, branch.tenant);
            let field = |seq, format, value| {
                let mut fact = mutation(seq, branch.tenant).changes.remove(0).fact;
                fact.props_ref = None;
                FieldChange {
                    fact,
                    model_id: seq as u32,
                    format,
                    value: Some(value),
                }
            };
            let media = MediaBatch {
                nodes: vec![(old.changes[0].fact.subject, true)],
                fields: vec![
                    field(4, FieldFormat::Text, FieldValue::Text("old text".into())),
                    field(
                        5,
                        FieldFormat::Dense {
                            dim: 2,
                            bit_width: 4,
                            metric: VectorMetric::SquaredL2,
                        },
                        FieldValue::Dense(Arc::from([1.0, 0.0])),
                    ),
                ],
            };
            let first = store
                .apply_multimodal(old.clone(), media, opts.clone())
                .await
                .unwrap();
            let mut inferred = mutation(3, branch.tenant).changes.remove(0);
            inferred.fact.handle.kind = FactKind::Inferred;
            inferred.fact.props_ref = None;
            store
                .publish_entailed(
                    &branch,
                    None,
                    EntailedCheckpoint {
                        epoch: first,
                        schema: SchemaEpoch(0),
                        rules: [7; 32],
                        recovery: Bytes::default(),
                    },
                    vec![inferred],
                )
                .await
                .unwrap();
            let mut shortened = action_request(branch.clone());
            shortened.expected_head = first;
            shortened.writes.changes[0].fact.valid =
                ValidInterval::new(TimestampNs(0), Some(TimestampNs(2))).unwrap();
            store.commit_action(shortened).await.unwrap();
            let mut remove = old;
            remove.changes[0].kind = ChangeKind::Retract;
            store.apply_batch(remove, opts).await.unwrap();
            if legacy {
                // Simulate upgrading a pre-index store, with all old data
                // intact but no identity accelerator or genesis certificate.
                let scope = store.branch(&branch).unwrap().scope;
                let mut batch = store.batch();
                for entry in store.action_ids.prefix(scope) {
                    batch.remove(&store.action_ids, entry.key().unwrap());
                }
                crate::persist(batch).unwrap();
            }
            let fork = BranchName {
                tenant: branch.tenant,
                name: "fork".into(),
            };
            store.create_branch(&branch, &fork).await.unwrap();
            fork
        });
        drop(store);
        let store = LocalStorage::open(&dir.path, [PredId::new(7)]).unwrap();
        block_on(async {
            let head = store.read_manifest(&fork, None).await.unwrap().commit;
            for id in [1, 3, 4, 5] {
                let mut action = action_request(fork.clone());
                action.writes = mutation(2, fork.tenant);
                action.writes.changes[0].fact.handle.id = FactId::new(1, id).unwrap();
                action.expected_head = head;
                assert!(matches!(
                    store.commit_action(action.clone()).await,
                    Err(Error::PermissionDenied)
                ));
                assert!(
                    store
                        .lookup_action_receipt(&action.key, action.request_hash)
                        .await
                        .unwrap()
                        .is_none()
                );
            }
            assert_eq!(store.read_manifest(&fork, None).await.unwrap().commit, head);
        });
    }
}

#[test]
fn action_wal_subprocess() {
    let Some(path) = std::env::var_os(DIRECTORY) else {
        return;
    };
    let store = LocalStorage::open(PathBuf::from(path), [PredId::new(7)]).unwrap();
    let branch = store.ensure_main(TenantId(1)).unwrap();
    block_on(store.commit_action(action_request(branch))).unwrap();
    panic!("child did not reach action commit failpoint");
}

#[test]
fn action_wal_cut_recovers_effect_and_receipt_together() {
    for (point, code, committed) in [("before", 71, false), ("after", 72, true)] {
        let dir = TestDir::new();
        let branch = LocalStorage::open(&dir.path, [PredId::new(7)])
            .unwrap()
            .ensure_main(TenantId(1))
            .unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "recovery_tests::action_wal_subprocess",
                "--nocapture",
            ])
            .env(CUT, point)
            .env(DIRECTORY, &dir.path)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let store = LocalStorage::open(&dir.path, [PredId::new(7)]).unwrap();
        let request = action_request(branch.clone());
        let expected_head = CommitEpoch(u64::from(committed));
        let receipt =
            block_on(store.lookup_action_receipt(&request.key, request.request_hash)).unwrap();
        assert_eq!(receipt.is_some(), committed);
        let head = block_on(store.read_manifest(&branch, None)).unwrap().commit;
        assert_eq!(head, expected_head);
        let view = SnapshotView {
            branch: branch.clone(),
            commit: head,
            valid_at: None,
        };
        assert_eq!(
            block_on(store.l0_delta_overlay(view))
                .unwrap()
                .changes
                .len(),
            usize::from(committed)
        );
        let replay = block_on(store.commit_action(request.clone())).unwrap();
        assert_eq!(replay.commit, CommitEpoch(1));
        assert_eq!(replay.output, request.output);
        if let Some(saved) = receipt {
            assert_eq!(replay, saved);
        }
        drop(store);
        let store = LocalStorage::open(&dir.path, [PredId::new(7)]).unwrap();
        assert_eq!(
            block_on(store.read_manifest(&branch, None)).unwrap().commit,
            CommitEpoch(1)
        );
        assert_eq!(
            block_on(store.lookup_action_receipt(&request.key, request.request_hash)).unwrap(),
            Some(replay.clone())
        );
        let replay_view = SnapshotView {
            branch,
            commit: replay.commit,
            valid_at: None,
        };
        block_on(verify(&store, replay_view.clone(), 1));
        let effects = block_on(store.l0_delta_overlay(replay_view)).unwrap();
        let [effect] = effects.changes.as_ref() else {
            panic!("a retried action must leave exactly one durable effect");
        };
        let expected = &request.writes.changes[0];
        assert_eq!(effect.kind, expected.kind);
        assert_eq!(effect.handle, expected.fact.handle);
        assert_eq!(effect.subject, expected.fact.subject);
        assert_eq!(effect.predicate, expected.fact.predicate);
        assert_eq!(EncodedValue::node(effect.object), expected.fact.object);
        assert_eq!(effect.valid, expected.fact.valid);
        assert_eq!(effect.confidence, expected.fact.confidence);
        assert_eq!(effect.props_ref, expected.fact.props_ref);
        println!(
            "crash_case cut={point} child_exit={code} recovered_head={} recovered_receipts={} replay_commit={} reopened_effects={} receipt_matches=true partial_commits=0 duplicate_effects=0",
            head.0,
            usize::from(committed),
            replay.commit.0,
            effects.changes.len()
        );
    }
}

#[test]
fn concurrent_action_replays_share_one_commit_and_parameters_are_scoped() {
    let dir = TestDir::new();
    let store = LocalStorage::open(&dir.path, [PredId::new(7)]).unwrap();
    let branch = store.ensure_main(TenantId(1)).unwrap();
    let request = action_request(branch.clone());
    let barrier = std::sync::Barrier::new(12);
    std::thread::scope(|scope| {
        let mut jobs = Vec::new();
        for _ in 0..12 {
            jobs.push(scope.spawn(|| {
                barrier.wait();
                block_on(store.commit_action(request.clone())).unwrap()
            }));
        }
        for job in jobs {
            let result = job.join().unwrap();
            assert_eq!(
                (result.commit, result.output),
                (CommitEpoch(1), request.output.clone())
            );
        }
    });
    block_on(async {
        let mut different = request.clone();
        different.request_hash = [4; 32];
        assert!(matches!(
            store.commit_action(different).await,
            Err(Error::IdempotencyConflict)
        ));
        assert_eq!(
            store.read_manifest(&branch, None).await.unwrap().commit,
            CommitEpoch(1)
        );
        let fork = BranchName {
            tenant: branch.tenant,
            name: "fork".into(),
        };
        store.create_branch(&branch, &fork).await.unwrap();
        let other_tenant = store.ensure_main(TenantId(2)).unwrap();
        for key in [
            ActionReceiptKey {
                principal: "another".into(),
                ..request.key.clone()
            },
            ActionReceiptKey {
                namespace: "another".into(),
                ..request.key.clone()
            },
            ActionReceiptKey {
                action: "another".into(),
                ..request.key.clone()
            },
            ActionReceiptKey {
                branch: fork,
                ..request.key.clone()
            },
            ActionReceiptKey {
                branch: other_tenant,
                ..request.key.clone()
            },
        ] {
            assert!(
                store
                    .lookup_action_receipt(&key, request.request_hash)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    });
}

#[test]
fn action_cas_cancel_and_timeout_publish_nothing_and_read_only_preserves_epoch() {
    let dir = TestDir::new();
    let store = LocalStorage::open(&dir.path, [PredId::new(7)]).unwrap();
    let branch = store.ensure_main(TenantId(1)).unwrap();
    let request = action_request(branch.clone());
    block_on(async {
        let stale = ActionCommit {
            expected_head: CommitEpoch(9),
            ..request.clone()
        };
        assert!(matches!(
            store.commit_action(stale).await,
            Err(Error::Conflict { .. })
        ));
        let timed_out = ActionCommit {
            control: ActionControl::new(std::time::Duration::ZERO),
            ..request.clone()
        };
        assert!(matches!(
            store.commit_action(timed_out).await,
            Err(Error::Timeout { .. })
        ));
        let cancelled = ActionCommit {
            control: ActionControl::new(std::time::Duration::from_secs(30)),
            ..request.clone()
        };
        cancelled.control.cancel();
        assert!(matches!(
            store.commit_action(cancelled).await,
            Err(Error::Cancelled { .. })
        ));
        assert!(
            store
                .lookup_action_receipt(&request.key, request.request_hash)
                .await
                .unwrap()
                .is_none()
        );
        let view = SnapshotView {
            branch: branch.clone(),
            commit: CommitEpoch(0),
            valid_at: None,
        };
        assert!(
            store
                .l0_delta_overlay(view)
                .await
                .unwrap()
                .changes
                .is_empty()
        );
        let read = ActionCommit {
            writes: WriteBatch::default(),
            ..request.clone()
        };
        let receipt = store.commit_action(read.clone()).await.unwrap();
        assert_eq!(receipt.commit, CommitEpoch(0));
        assert_eq!(store.commit_action(read).await.unwrap(), receipt);
        assert_eq!(
            store.read_manifest(&branch, None).await.unwrap().commit,
            CommitEpoch(0)
        );
    });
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
