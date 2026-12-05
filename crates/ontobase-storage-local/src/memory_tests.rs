use crate::{LocalStorage, test_common::TestDir};
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_traits::*;
use std::{path::Path, process::Command, time::Duration};

const TENANT: TenantId = TenantId(11);

fn slot() -> MemorySlot {
    MemorySlot {
        subject: NodeId::Entity(EntityId::new(11, 1).unwrap()),
        predicate: PredId::new(7),
    }
}

fn row(id: u64, start: i64, end: Option<i64>, value: i64) -> FactChange {
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(11, id).unwrap(),
                tenant: TENANT,
                kind: FactKind::Stated,
                namespace: "memory".into(),
                trust: TrustTier::ExternalUntrusted,
                policy_tags: Default::default(),
            },
            subject: slot().subject,
            predicate: slot().predicate,
            object: EncodedValue::int64(value),
            valid: ValidInterval::new(TimestampNs(start), end.map(TimestampNs)).unwrap(),
            confidence: Confidence::ONE,
            props_ref: None,
        },
    }
}

fn schema(epoch: u64, managed: bool) -> OntologyDefinition {
    let mut model = OntologyDefinition::new(epoch, 1);
    for p in [7, 8] {
        model.tbox.predicates.insert(
            p,
            Property {
                name: format!("p{p}"),
                datatype: Datatype::Int64,
                domain: None,
                range: None,
            },
        );
    }
    // An OWL-functional role is independent from the temporal annotation.
    model.rbox.functional.insert(8);
    if managed {
        model.functional_at_time.insert(7);
    }
    model
}

async fn open(path: &Path) -> (LocalStorage, BranchName) {
    let db = LocalStorage::open(path, []).unwrap();
    let branch = db.ensure_main(TENANT).unwrap();
    if db.branch_version(&branch).await.unwrap().schema == SchemaEpoch(0) {
        let version = db.branch_version(&branch).await.unwrap();
        db.publish_schema(&version, schema(1, true).to_bytes().unwrap().into())
            .await
            .unwrap();
    }
    (db, branch)
}

async fn command(
    db: &LocalStorage,
    branch: &BranchName,
    key: &str,
    changes: Vec<FactChange>,
) -> MemoryCommit {
    let version = db.branch_version(branch).await.unwrap();
    let lease = db
        .acquire_write_lease(&version, Duration::from_secs(30))
        .await
        .unwrap();
    let action = ActionCommit {
        key: ActionReceiptKey {
            branch: branch.clone(),
            principal: "host".into(),
            namespace: "memory".into(),
            action: "memory".into(),
            key: key.into(),
        },
        request_hash: *blake3::hash(key.as_bytes()).as_bytes(),
        expected_head: version.head,
        writes: WriteBatch {
            changes,
            properties: vec![],
        },
        output: Bytes::from_static(b"saved"),
        control: ActionControl::new(Duration::from_secs(30)),
    };
    MemoryCommit {
        advance_epoch: false,
        action,
        lease,
        schema: version.schema,
        slot: Some(slot()),
        media: Default::default(),
        origins: Default::default(),
        texts: Default::default(),
        checkpoint: None,
    }
}

fn cursor() -> MemoryCheckpointUpdate {
    MemoryCheckpointUpdate {
        key: Bytes::from_static(b"source"),
        expected: None,
        revision: 9,
        value: Bytes::from_static(b"versioned state"),
    }
}

#[test]
fn managed_gate_rejects_every_direct_publisher_and_allows_owl_functional() {
    block_on(async {
        let dir = TestDir::new();
        let (db, b) = open(&dir.path).await;
        let v = db.branch_version(&b).await.unwrap();
        let req = command(&db, &b, "ordinary", vec![row(1, 0, None, 1)]).await;
        let writes = req.action.writes.clone();
        let opts = WriteOptions {
            branch: b.clone(),
            expected_head: Some(v.head),
        };
        let mut ordinary = writes.clone();
        for kind in [ChangeKind::Insert, ChangeKind::Retract] {
            ordinary.changes[0].kind = kind;
            assert!(matches!(
                db.apply_batch(ordinary.clone(), opts.clone()).await,
                Err(Error::PermissionDenied)
            ));
        }
        assert!(matches!(
            db.apply_conditional(writes.clone(), Default::default(), &req.lease, v.head)
                .await,
            Err(Error::PermissionDenied)
        ));
        assert!(matches!(
            db.commit_action(req.action.clone()).await,
            Err(Error::PermissionDenied)
        ));
        let source = ExtractionSupport {
            source: ExtractionSource {
                passage: slot().subject,
                body: FactId::new(11, 14).unwrap(),
            },
            evidence: vec![],
        };
        let ext = ExtractionCommit {
            action: req.action.clone(),
            lease: req.lease.clone(),
            texts: Default::default(),
            origins: [(writes.changes[0].fact.handle.id, source)].into(),
        };
        assert!(matches!(
            db.commit_extraction(ext).await,
            Err(Error::PermissionDenied)
        ));
        let media = MediaBatch {
            nodes: vec![],
            fields: vec![FieldChange {
                fact: writes.changes[0].fact.clone(),
                model_id: 1,
                format: FieldFormat::Text,
                value: Some(FieldValue::Text("sample".into())),
            }],
        };
        assert!(matches!(
            db.apply_multimodal(Default::default(), media, opts.clone())
                .await,
            Err(Error::PermissionDenied)
        ));
        assert_eq!(db.branch_version(&b).await.unwrap(), v);
        assert!(
            db.lookup_action_receipt(&req.action.key, req.action.request_hash)
                .await
                .unwrap()
                .is_none()
        );
        ordinary.changes[0].kind = ChangeKind::Insert;
        ordinary.changes[0].fact.predicate = PredId::new(8);
        db.apply_batch(ordinary, opts).await.unwrap();
        assert!(matches!(
            db.commit_memory(command(&db, &b, "reuse", vec![row(1, 0, None, 1)]).await)
                .await,
            Err(Error::PermissionDenied | Error::MemoryTimelineConflict)
        ));
    })
}

#[test]
fn closed_slots_reopen_at_or_after_boundary_with_new_ids_only() {
    block_on(async {
        for gap in [0, 3] {
            let dir = TestDir::new();
            let (db, b) = open(&dir.path).await;
            let first = command(&db, &b, "first", vec![row(1, i64::MIN, None, 3)]).await;
            let opening = db.commit_memory(first.clone()).await.unwrap();
            assert_eq!(db.commit_memory(first.clone()).await.unwrap(), opening);
            let mut mutated = first;
            mutated.action.request_hash = [7; 32];
            assert!(matches!(
                db.commit_memory(mutated).await,
                Err(Error::IdempotencyConflict)
            ));
            let close = command(&db, &b, "close", vec![row(1, i64::MIN, Some(0), 3)]).await;
            let closed = db.commit_memory(close).await.unwrap().commit;
            for (key, id, t) in [("late", 2, -1), ("same-id", 1, 0)] {
                let rejected = command(&db, &b, key, vec![row(id, t, None, 3)]).await;
                assert!(matches!(
                    db.commit_memory(rejected).await,
                    Err(Error::MemoryTimelineConflict)
                ));
                assert_eq!(db.branch_version(&b).await.unwrap().head, closed);
            }
            let reopen = command(&db, &b, "reopen", vec![row(2, gap, None, 3)]).await;
            let reopened = db.commit_memory(reopen).await.unwrap().commit;
            drop(db);
            let (db, _) = open(&dir.path).await;
            for (commit, id, end) in [
                (opening.commit, 1, None),
                (closed, 1, Some(0)),
                (reopened, 2, None),
            ] {
                let view = SnapshotView {
                    branch: b.clone(),
                    commit,
                    valid_at: None,
                };
                let actual = db.memory_slot(&view, slot()).await.unwrap().unwrap();
                assert_eq!(actual.handle.id, FactId::new(11, id).unwrap());
                assert_eq!(actual.valid.end().map(|t| t.0), end);
            }
            let close = command(&db, &b, "max", vec![row(2, gap, Some(i64::MAX), 3)]).await;
            db.commit_memory(close).await.unwrap();
            let open = command(&db, &b, "last-ns", vec![row(3, i64::MAX, None, 3)]).await;
            db.commit_memory(open).await.unwrap();
        }
    })
}

#[test]
fn hard_exit_recovers_slot_receipt_and_cursor_at_the_same_stated_epoch() {
    block_on(async {
        if let Some(path) = std::env::var_os("ONTOBASE_MEMORY_CRASH_DIRECTORY") {
            let (db, b) = open(Path::new(&path)).await;
            let mut cmd = command(&db, &b, "transition", vec![row(1, 5, None, 1)]).await;
            cmd.checkpoint = Some(cursor());
            db.commit_memory(cmd).await.unwrap();
            panic!("WAL failpoint not reached");
        }
        for (point, code, committed) in [("before", 71, false), ("after", 72, true)] {
            let dir = TestDir::new();
            let (db, b) = open(&dir.path).await;
            let base = db.branch_version(&b).await.unwrap();
            drop(db);
            let child=Command::new(std::env::current_exe().unwrap()).args(["--exact","memory_tests::hard_exit_recovers_slot_receipt_and_cursor_at_the_same_stated_epoch","--nocapture"])
                .env("ONTOBASE_TEST_WAL_CUT",point).env("ONTOBASE_TEST_WAL_DIRECTORY",&dir.path).env("ONTOBASE_MEMORY_CRASH_DIRECTORY",&dir.path).output().unwrap();
            assert_eq!(
                child.status.code(),
                Some(code),
                "{}",
                String::from_utf8_lossy(&child.stderr)
            );
            let (db, _) = open(&dir.path).await;
            let version = db.branch_version(&b).await.unwrap();
            let view = SnapshotView {
                branch: b.clone(),
                commit: version.head,
                valid_at: None,
            };
            assert_eq!(
                db.memory_slot(&view, slot()).await.unwrap().is_some(),
                committed
            );
            assert_eq!(
                db.memory_checkpoint(&version, b"source")
                    .await
                    .unwrap()
                    .is_some(),
                committed
            );
            let mut replay = command(&db, &b, "transition", vec![row(1, 5, None, 1)]).await;
            replay.checkpoint = Some(cursor());
            assert_eq!(
                db.lookup_memory_receipt(&replay.action.key, replay.action.request_hash)
                    .await
                    .unwrap()
                    .is_some(),
                committed
            );
            let saved = db.commit_memory(replay.clone()).await.unwrap();
            assert_eq!(saved.commit, CommitEpoch(base.head.0 + 1));
            assert_eq!(db.commit_memory(replay).await.unwrap(), saved);
            assert_eq!(db.branch_version(&b).await.unwrap().head, saved.commit);
            println!(
                "cut={point} exit={code} recovered_complete={committed} replay_source_epochs=1"
            );
        }
    })
}

#[test]
fn fork_inherits_slot_independent_proofs_and_tiers_but_starts_its_own_cursor() {
    block_on(async {
        let dir = TestDir::new();
        let (db, b) = open(&dir.path).await;
        let root = FactId::new(11, 10).unwrap();
        let id = FactId::new(11, 1).unwrap();
        let proofs: Vec<_> = [20, 21]
            .into_iter()
            .map(|w| ExtractionSupport {
                source: ExtractionSource {
                    passage: slot().subject,
                    body: root,
                },
                evidence: vec![FactId::new(11, w).unwrap()],
            })
            .collect();
        let desc: Bytes = [MEMORY_DESCRIPTOR_PREFIX, &id.to_be_bytes()]
            .concat()
            .into();
        let mut cmd = command(&db, &b, "derived", vec![row(1, 1, None, 9)]).await;
        let base = cmd.action.expected_head;
        cmd.origins.insert(id, proofs.clone());
        cmd.checkpoint = Some(MemoryCheckpointUpdate {
            key: desc.clone(),
            expected: None,
            revision: 1,
            value: Bytes::from_static(b"semantic-v1"),
        });
        let receipt = db.commit_memory(cmd.clone()).await.unwrap();
        let main = db.branch_version(&b).await.unwrap();
        db.checkpoint_memory(&main, &cmd.lease, cursor())
            .await
            .unwrap();
        let mut stale = cursor();
        stale.value = Bytes::from_static(b"conflicting offset");
        assert!(matches!(
            db.checkpoint_memory(&main, &cmd.lease, stale).await,
            Err(Error::IdempotencyConflict)
        ));
        assert_eq!(db.branch_version(&b).await.unwrap().head, receipt.commit);
        let fork = BranchName {
            tenant: TENANT,
            name: "a".into(),
        };
        db.create_branch(&b, &fork).await.unwrap();
        for branch in [&b, &fork] {
            let v = db.branch_version(branch).await.unwrap();
            let current = SnapshotView {
                branch: branch.clone(),
                commit: v.head,
                valid_at: None,
            };
            let old = SnapshotView {
                commit: base,
                ..current.clone()
            };
            assert_eq!(
                db.memory_descriptors(&current, &[id]).await.unwrap(),
                [Some(Bytes::from_static(b"semantic-v1"))]
            );
            assert_eq!(db.memory_descriptors(&old, &[id]).await.unwrap(), [None]);
            assert!(db.extraction_supports(&old, &[id]).await.unwrap()[0].is_empty());
            assert_eq!(
                db.extraction_supports(&current, &[id]).await.unwrap()[0],
                proofs
            );
            assert_eq!(
                db.memory_dependents(&current, root, 8).await.unwrap(),
                vec![id]
            );
            assert!(
                db.memory_dependents(&old, root, 8)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                db.memory_slot(&current, slot())
                    .await
                    .unwrap()
                    .unwrap()
                    .handle
                    .id,
                id
            );
            assert_eq!(
                db.memory_checkpoint(&v, &desc)
                    .await
                    .unwrap()
                    .unwrap()
                    .value,
                b"semantic-v1"[..]
            );
            assert_eq!(
                db.memory_checkpoint(&v, &cursor().key)
                    .await
                    .unwrap()
                    .is_some(),
                branch == &b
            );
            let key = ActionReceiptKey {
                branch: branch.clone(),
                ..cmd.action.key.clone()
            };
            assert_eq!(
                db.lookup_memory_receipt(&key, cmd.action.request_hash)
                    .await
                    .unwrap()
                    .is_some(),
                branch == &b
            );
        }
    })
}

#[test]
fn managed_catalog_requires_explicit_migration_for_prior_rows_and_external_manifests() {
    block_on(async {
        let dir = TestDir::new();
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let b = db.ensure_main(TENANT).unwrap();
        db.apply_batch(
            WriteBatch {
                changes: vec![row(1, 1, None, 9)],
                ..Default::default()
            },
            WriteOptions {
                branch: b.clone(),
                expected_head: None,
            },
        )
        .await
        .unwrap();
        let v = db.branch_version(&b).await.unwrap();
        assert!(matches!(
            db.publish_schema(&v, schema(1, true).to_bytes().unwrap().into())
                .await,
            Err(Error::Unsupported { .. })
        ));
        assert_eq!(db.branch_version(&b).await.unwrap(), v);
        let fresh = TestDir::new();
        let (clean, b) = open(&fresh.path).await;
        let state = clean.read_manifest(&b, None).await.unwrap();
        let delta = ManifestDelta {
            expected_head: state.commit,
            next: SemanticSnapshot {
                commit: CommitEpoch(state.commit.0 + 1),
                lake: Some(LakeSnapshots {
                    objects: 2,
                    stated_facts: 1,
                    inferred_facts: 0,
                }),
                ..state.clone()
            },
        };
        assert!(matches!(
            clean.commit_manifest(delta).await,
            Err(Error::Unsupported { .. })
        ));
        let v = clean.branch_version(&b).await.unwrap();
        assert!(matches!(
            clean
                .publish_schema(&v, schema(2, false).to_bytes().unwrap().into())
                .await,
            Err(Error::Unsupported { .. })
        ));
        assert_eq!(clean.branch_version(&b).await.unwrap(), v);
    })
}
