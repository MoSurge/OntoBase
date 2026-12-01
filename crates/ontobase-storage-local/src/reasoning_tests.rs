use crate::{LocalStorage, test_common::TestDir};
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_traits::*;
use std::{path::PathBuf, process::Command};

fn row(tenant: TenantId, id: u64, kind: FactKind) -> FactChange {
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            handle: FactHandle {
                tenant,
                id: FactId::new(0, id).unwrap(),
                namespace: "research".into(),
                kind,
                trust: TrustTier::UserDirect,
                policy_tags: Default::default(),
            },
            subject: NodeId::Entity(EntityId::new(0, id).unwrap()),
            predicate: PredId::new(2),
            object: EncodedValue::int64(-11),
            valid: ValidInterval::new(TimestampNs(-3), None).unwrap(),
            confidence: Confidence::from_bits(0x3c00).unwrap(),
            props_ref: None,
        },
    }
}

fn snapshot(branch: &BranchName, commit: CommitEpoch, point: Option<i64>) -> SnapshotView {
    SnapshotView {
        branch: branch.clone(),
        commit,
        valid_at: point.map(TimestampNs),
    }
}

fn checkpoint(epoch: CommitEpoch) -> EntailedCheckpoint {
    EntailedCheckpoint {
        epoch,
        schema: SchemaEpoch(0),
        rules: [4; 32],
        recovery: Bytes::copy_from_slice(&epoch.0.to_be_bytes()),
    }
}

async fn write(store: &LocalStorage, name: &BranchName, changes: Vec<FactChange>) -> CommitEpoch {
    store
        .apply_batch(
            WriteBatch {
                changes,
                ..Default::default()
            },
            WriteOptions {
                branch: name.clone(),
                expected_head: None,
            },
        )
        .await
        .unwrap()
}

#[test]
fn journal_and_entailed_history_survive_fork_gaps_shortening_retraction_and_reopen() {
    let dir = TestDir::new();
    let store = LocalStorage::open(&dir.path, []).unwrap();
    let branch = store.ensure_main(TenantId(1)).unwrap();
    let other = store.ensure_main(TenantId(2)).unwrap();
    let fork = BranchName {
        tenant: branch.tenant,
        name: "fork".into(),
    };
    let (first, second, third) = block_on(async {
        let item = row(branch.tenant, 1, FactKind::Stated);
        let first = write(&store, &branch, vec![item.clone()]).await;
        let output = row(branch.tenant, 50, FactKind::Inferred);
        assert!(matches!(
            store.inferred_facts(snapshot(&branch, first, None)).await,
            Err(Error::NotEntailed { .. })
        ));
        store
            .publish_entailed(&branch, None, checkpoint(first), vec![output.clone()])
            .await
            .unwrap();
        store.create_branch(&branch, &fork).await.unwrap();
        write(&store, &other, vec![]).await;
        let mut shorter = item;
        shorter.fact.valid = ValidInterval::new(TimestampNs(-3), Some(TimestampNs(2))).unwrap();
        let second = write(&store, &branch, vec![shorter.clone()]).await;
        assert!(second.0 > first.0 + 1);
        let mut retract = shorter.clone();
        retract.kind = ChangeKind::Retract;
        let third = write(&store, &branch, vec![retract]).await;
        for (after, epoch, kind, end) in [
            (None, CommitEpoch(0), None, None),
            (Some(CommitEpoch(0)), first, Some(ChangeKind::Insert), None),
            (
                Some(first),
                second,
                Some(ChangeKind::Insert),
                Some(TimestampNs(2)),
            ),
            (
                Some(second),
                third,
                Some(ChangeKind::Retract),
                Some(TimestampNs(2)),
            ),
        ] {
            let src = store
                .next_stated_commit(&branch, after, third)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(src.epoch, epoch);
            assert_eq!(src.changes.first().map(|c| c.kind), kind);
            if let Some(c) = src.changes.first() {
                assert_eq!(c.fact.handle.kind, FactKind::Stated);
                assert_eq!(c.fact.object, EncodedValue::int64(-11));
                assert_eq!(c.fact.valid.end(), end);
            }
        }
        assert!(
            store
                .next_stated_commit(&branch, Some(third), third)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .publish_entailed(&branch, Some(first), checkpoint(third), vec![])
                .await
                .is_err()
        );
        let wrong = EntailedCheckpoint {
            rules: [7; 32],
            ..checkpoint(second)
        };
        assert!(
            store
                .publish_entailed(&branch, Some(first), wrong, vec![])
                .await
                .is_err()
        );
        assert!(matches!(
            store.inferred_facts(snapshot(&branch, second, None)).await,
            Err(Error::NotEntailed { .. })
        ));
        let mut cut = output.clone();
        cut.fact.valid = shorter.fact.valid;
        store
            .publish_entailed(&branch, Some(first), checkpoint(second), vec![cut.clone()])
            .await
            .unwrap();
        // Same publication is idempotent, including after a more recent commit.
        store
            .publish_entailed(&branch, None, checkpoint(first), vec![output])
            .await
            .unwrap();
        cut.kind = ChangeKind::Retract;
        store
            .publish_entailed(&branch, Some(second), checkpoint(third), vec![cut])
            .await
            .unwrap();
        assert_eq!(
            store.read_manifest(&branch, None).await.unwrap().commit,
            third
        );
        assert_eq!(
            store.entailed_checkpoint(&fork, None).await.unwrap(),
            Some(checkpoint(first))
        );
        assert_eq!(store.entailed_checkpoint(&other, None).await.unwrap(), None);
        (first, second, third)
    });
    drop(store);
    let store = LocalStorage::open(&dir.path, []).unwrap();
    block_on(async {
        assert_eq!(
            store.entailed_checkpoint(&branch, None).await.unwrap(),
            Some(checkpoint(third))
        );
        assert_eq!(
            store
                .inferred_facts(snapshot(&branch, first, Some(2)))
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            store
                .inferred_facts(snapshot(&branch, second, Some(2)))
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .inferred_facts(snapshot(&branch, second, Some(1)))
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            store
                .inferred_facts(snapshot(&branch, third, None))
                .await
                .unwrap()
                .is_empty()
        );
        let fork_next = write(&store, &fork, vec![]).await;
        store
            .publish_entailed(&fork, Some(first), checkpoint(fork_next), vec![])
            .await
            .unwrap();
        assert_eq!(
            store
                .inferred_facts(snapshot(&fork, fork_next, Some(2)))
                .await
                .unwrap()
                .len(),
            1
        );
    });
}

#[test]
fn pre_sprint5_hot_branches_certify_from_retained_manifest_history() {
    let dir = TestDir::new();
    let store = LocalStorage::open(&dir.path, []).unwrap();
    let main = store.ensure_main(TenantId(5)).unwrap();
    let epoch = block_on(write(
        &store,
        &main,
        vec![row(main.tenant, 1, FactKind::Stated)],
    ));
    let key = |name: &BranchName| [store.branch(name).unwrap().scope.as_slice(), b"S"].concat();
    let main_key = key(&main);
    let mut batch = store.batch();
    batch.remove(&store.inference, main_key.clone());
    crate::persist(batch).unwrap();
    let fork = BranchName {
        name: "legacy-fork".into(),
        ..main.clone()
    };
    block_on(store.create_branch(&main, &fork)).unwrap();
    let fork_key = key(&fork);
    assert!(store.inference.get(&fork_key).unwrap().is_none());
    drop(store);
    let store = LocalStorage::open(&dir.path, []).unwrap();
    block_on(async {
        for (name, key) in [(&main, main_key), (&fork, fork_key)] {
            store
                .check_stated_snapshot(&snapshot(name, epoch, None))
                .await
                .unwrap();
            assert_eq!(
                store.inference.get(key).unwrap().as_deref(),
                Some([1u8].as_slice())
            );
            let source = store
                .next_stated_commit(name, Some(CommitEpoch(0)), epoch)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(source.changes.len(), 1);
        }
    });
}

#[test]
fn imported_and_legacy_source_gaps_fail_closed_while_certified_compaction_replays() {
    let dir = TestDir::new();
    let store = LocalStorage::open(&dir.path, []).unwrap();
    let branch = store.ensure_main(TenantId(3)).unwrap();
    block_on(async {
        let first = write(
            &store,
            &branch,
            vec![row(branch.tenant, 1, FactKind::Stated)],
        )
        .await;
        let compacted = store
            .compact(&branch, CompactionOptions::default())
            .await
            .unwrap()
            .snapshot
            .commit;
        assert!(
            store
                .next_stated_commit(&branch, Some(first), compacted)
                .await
                .unwrap()
                .unwrap()
                .changes
                .is_empty()
        );
        let seg = ontobase_segment::encode_segment(branch.tenant, &[], &[]).unwrap();
        store
            .check_stated_snapshot(&snapshot(&branch, compacted, None))
            .await
            .unwrap();
        store.import_segment(&seg).await.unwrap();
        let prior = store.read_manifest(&branch, None).await.unwrap();
        let next = CommitEpoch(prior.commit.0 + 1);
        store
            .commit_manifest(ManifestDelta {
                expected_head: prior.commit,
                next: SemanticSnapshot {
                    commit: next,
                    segments: vec![seg.id].into(),
                    ..prior
                },
            })
            .await
            .unwrap();
        store
            .check_stated_snapshot(&snapshot(&branch, compacted, None))
            .await
            .unwrap();
        assert!(matches!(
            store
                .check_stated_snapshot(&snapshot(&branch, next, None))
                .await,
            Err(Error::Unsupported { .. })
        ));
        // Pre-certificate branches must reconstruct the exact historical
        // cutoff too, including preservation of earlier certified compaction.
        let key = ActionReceiptKey {
            branch: branch.clone(),
            principal: "caller".into(),
            namespace: "research".into(),
            action: "write".into(),
            key: "external-head".into(),
        };
        let action = ActionCommit {
            key: key.clone(),
            request_hash: [1; 32],
            expected_head: next,
            writes: WriteBatch {
                changes: vec![row(branch.tenant, 6, FactKind::Stated)],
                ..Default::default()
            },
            output: Bytes::default(),
            control: ActionControl::new(std::time::Duration::from_secs(5)),
        };
        assert!(matches!(
            store.commit_action(action).await,
            Err(Error::Unsupported { .. })
        ));
        assert!(
            store
                .lookup_action_receipt(&key, [1; 32])
                .await
                .unwrap()
                .is_none()
        );
        let scope = store.branch(&branch).unwrap().scope;
        let mut batch = store.batch();
        for &tag in b"SU" {
            batch.remove(&store.inference, [scope.as_slice(), &[tag]].concat());
        }
        crate::persist(batch).unwrap();
        store
            .check_stated_snapshot_readonly(&snapshot(&branch, compacted, None))
            .await
            .unwrap();
        assert!(matches!(
            store
                .check_stated_snapshot_readonly(&snapshot(&branch, next, None))
                .await,
            Err(Error::Unsupported { .. })
        ));
        for &tag in b"SU" {
            assert!(
                store
                    .inference
                    .get([scope.as_slice(), &[tag]].concat())
                    .unwrap()
                    .is_none()
            );
        }
        store
            .check_stated_snapshot(&snapshot(&branch, compacted, None))
            .await
            .unwrap();
        assert!(matches!(
            store
                .check_stated_snapshot(&snapshot(&branch, next, None))
                .await,
            Err(Error::Unsupported { .. })
        ));
        let fork = BranchName {
            tenant: branch.tenant,
            name: "external-fork".into(),
        };
        store.create_branch(&branch, &fork).await.unwrap();
        assert!(matches!(
            store
                .check_stated_snapshot(&snapshot(&fork, next, None))
                .await,
            Err(Error::Unsupported { .. })
        ));
        assert!(matches!(
            store
                .next_stated_commit(&branch, Some(compacted), next)
                .await,
            Err(Error::Unsupported { .. })
        ));
        assert!(
            store
                .publish_entailed(&branch, None, checkpoint(next), vec![])
                .await
                .is_err()
        );
        assert_eq!(
            store.entailed_checkpoint(&branch, None).await.unwrap(),
            None
        );

        let scope = store.branch(&branch).unwrap().scope;
        let key = crate::manifest::history_key(&scope, first);
        let mut old = store.history.get(&key).unwrap().unwrap().to_vec();
        old[0] = 1;
        let mut batch = store.batch();
        batch.insert(&store.history, key.clone(), old);
        batch.remove(&store.journal, key);
        crate::persist(batch).unwrap();
        assert!(matches!(
            store
                .next_stated_commit(&branch, Some(CommitEpoch(0)), first)
                .await,
            Err(Error::Unsupported { .. })
        ));
    });
}

#[test]
fn racing_inference_cas_exposes_one_complete_publication_per_reader() {
    use std::{
        sync::Barrier,
        thread,
        time::{Duration, Instant},
    };
    let dir = TestDir::new();
    let store = LocalStorage::open(&dir.path, []).unwrap();
    let branch = store.ensure_main(TenantId(1)).unwrap();
    let epoch = block_on(write(&store, &branch, vec![]));
    let barrier = Barrier::new(4);
    let publish = |start| {
        let delta = (start..start + 128)
            .map(|id| row(branch.tenant, id, FactKind::Inferred))
            .collect();
        barrier.wait();
        block_on(store.publish_entailed(&branch, None, checkpoint(epoch), delta)).is_ok()
    };
    let read = || {
        barrier.wait();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match block_on(store.inferred_facts(snapshot(&branch, epoch, None))) {
                Err(Error::NotEntailed { .. }) if Instant::now() < deadline => thread::yield_now(),
                Ok(rows) => {
                    let ids: std::collections::BTreeSet<_> =
                        rows.into_iter().map(|f| f.handle.id).collect();
                    for start in [1, 501] {
                        if (start..start + 128)
                            .map(|id| FactId::new(0, id).unwrap())
                            .eq(ids.iter().copied())
                        {
                            return start;
                        }
                    }
                    panic!(
                        "reader saw partial or interleaved publication: {} rows",
                        ids.len()
                    );
                }
                Err(other) => panic!("reader timed out or failed: {other}"),
            }
        }
    };
    thread::scope(|scope| {
        let first = scope.spawn(|| publish(1));
        let second = scope.spawn(|| publish(501));
        let a = scope.spawn(read);
        let b = scope.spawn(read);
        let first_won = first.join().unwrap();
        assert_ne!(first_won, second.join().unwrap());
        let winner = if first_won { 1 } else { 501 };
        assert_eq!(a.join().unwrap(), winner);
        assert_eq!(b.join().unwrap(), winner);
    });
    assert_eq!(
        block_on(store.read_manifest(&branch, None)).unwrap().commit,
        epoch
    );
}

#[test]
fn crash_at_entailed_publication_exposes_all_or_none() {
    const DIRECTORY: &str = "ONTOBASE_TEST_WAL_DIRECTORY";
    const CUT: &str = "ONTOBASE_TEST_WAL_CUT";
    if let Some(path) = std::env::var_os(DIRECTORY) {
        let store = LocalStorage::open(PathBuf::from(path), []).unwrap();
        let branch = store.ensure_main(TenantId(1)).unwrap();
        let changes = (1..=32)
            .map(|id| row(branch.tenant, id, FactKind::Inferred))
            .collect();
        block_on(store.publish_entailed(&branch, None, checkpoint(CommitEpoch(1)), changes))
            .unwrap();
        panic!("did not reach inference publication failpoint");
    }
    for (point, committed) in [("before-entailed", false), ("after-entailed", true)] {
        let dir = TestDir::new();
        let store = LocalStorage::open(&dir.path, []).unwrap();
        let branch = store.ensure_main(TenantId(1)).unwrap();
        let epoch = block_on(write(&store, &branch, vec![]));
        drop(store);
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "reasoning_tests::crash_at_entailed_publication_exposes_all_or_none",
            ])
            .env(CUT, point)
            .env(DIRECTORY, &dir.path)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(72),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let store = LocalStorage::open(&dir.path, []).unwrap();
        assert_eq!(
            block_on(store.read_manifest(&branch, None)).unwrap().commit,
            epoch
        );
        assert_eq!(
            block_on(store.entailed_checkpoint(&branch, None)).unwrap(),
            committed.then(|| checkpoint(epoch))
        );
        let facts = block_on(store.inferred_facts(snapshot(&branch, epoch, None)));
        if committed {
            assert_eq!(facts.unwrap().len(), 32);
        } else {
            assert!(matches!(facts, Err(Error::NotEntailed { .. })));
        }
    }
}
