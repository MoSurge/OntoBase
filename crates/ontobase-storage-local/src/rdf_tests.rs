//! Mixed physical members, source journal recovery and lazy v0.2 format fencing.
use crate::LocalStorage;
use futures_executor::block_on;
use ontobase_id::{
    EntityId,
    dictionary::{fingerprint, first_id},
};
use ontobase_traits::*;
use std::{
    collections::BTreeSet,
    future::poll_fn,
    ops::Bound::Unbounded,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

const TEXT: &str = "a durable UTF-8 source for RDF dictionary atomicity";
const P: PredId = PredId::new(7);
fn row(id: u64) -> FactChange {
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(1, id).unwrap(),
                tenant: TenantId(1),
                kind: FactKind::Stated,
                namespace: "rdf".into(),
                trust: TrustTier::ExternalUntrusted,
                policy_tags: Default::default(),
            },
            subject: NodeId::Entity(EntityId::new(1, 100).unwrap()),
            predicate: P,
            object: EncodedValue::int64(1),
            valid: ValidInterval::new(TimestampNs(-5), Some(TimestampNs(10))).unwrap(),
            confidence: Confidence::ONE,
            props_ref: None,
        },
    }
}
fn member(id: u64, term: &'static [u8]) -> RdfMemberChange {
    RdfMemberChange {
        change: row(id),
        terms: Bytes::from_static(term),
    }
}
fn open(path: &Path, pos: &[PredId]) -> (LocalStorage, BranchName) {
    let db = LocalStorage::open(path, pos.iter().copied()).unwrap();
    let branch = db.ensure_main(TenantId(1)).unwrap();
    (db, branch)
}
fn opts(b: &BranchName) -> WriteOptions {
    WriteOptions {
        branch: b.clone(),
        expected_head: None,
    }
}
fn key(b: &BranchName, name: &str) -> ActionReceiptKey {
    ActionReceiptKey {
        branch: b.clone(),
        principal: "host".into(),
        namespace: "rdf".into(),
        action: "import-rdf".into(),
        key: name.into(),
    }
}
async fn command(
    db: &LocalStorage,
    b: &BranchName,
    name: &str,
    changes: Vec<RdfMemberChange>,
) -> RdfCommit {
    let version = db.branch_version(b).await.unwrap();
    RdfCommit {
        lease: db
            .acquire_write_lease(&version, Duration::from_secs(30))
            .await
            .unwrap(),
        texts: Default::default(),
        fresh_nodes: Default::default(),
        members: changes,
        action: ActionCommit {
            key: key(b, name),
            request_hash: *blake3::hash(name.as_bytes()).as_bytes(),
            expected_head: version.head,
            writes: Default::default(),
            output: Bytes::from_static(b"saved"),
            control: ActionControl::new(Duration::from_secs(30)),
        },
    }
}
async fn native(db: &LocalStorage, b: &BranchName, change: FactChange) -> Result<CommitEpoch> {
    db.apply_batch(
        WriteBatch {
            changes: vec![change],
            properties: vec![],
        },
        opts(b),
    )
    .await
}
fn view(b: &BranchName, epoch: CommitEpoch) -> SnapshotView {
    SnapshotView {
        branch: b.clone(),
        commit: epoch,
        valid_at: None,
    }
}
async fn visible(mut rows: FactStream) -> BTreeSet<FactId> {
    let mut keys = BTreeSet::new();
    while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
        let f = row.unwrap().fact;
        assert!(keys.insert(f.handle.id));
    }
    keys
}
async fn assert_rows(db: &LocalStorage, b: &BranchName, e: CommitEpoch, expected: &[u64]) {
    let v = view(b, e);
    let expected = expected
        .iter()
        .map(|&id| FactId::new(1, id).unwrap())
        .collect::<BTreeSet<_>>();
    for stream in [
        db.scan_spo(
            SpoRange {
                start: Unbounded,
                end: Unbounded,
            },
            v.clone(),
        )
        .await
        .unwrap(),
        db.scan_pos(
            PosRange {
                kind: FactKind::Stated,
                predicate: P,
                start: Unbounded,
                end: Unbounded,
            },
            v.clone(),
        )
        .await
        .unwrap(),
        db.scan_osp(
            OspRange {
                kind: FactKind::Stated,
                object: EncodedValue::int64(1),
                start: Unbounded,
                end: Unbounded,
            },
            v.clone(),
        )
        .await
        .unwrap(),
    ] {
        assert_eq!(visible(stream).await, expected);
    }
}
fn marker(db: &LocalStorage) -> u8 {
    db.settings.get("format-pos").unwrap().unwrap()[0]
}
#[test]
fn forty_tag_grants_match_across_hidden_siblings_retraction_history_and_backfill() {
    block_on(async {
        let allowed: PolicyTagSet = (0..40).map(|i| format!("t{i:02}").into()).collect();
        let mut forbidden = allowed.clone();
        forbidden.insert("z-private".into());
        let tagged = |id: u64, set: &PolicyTagSet| {
            let mut edit = row(id);
            edit.fact.object = EncodedValue::int64(id as i64);
            edit.fact.handle.policy_tags = set.clone().into();
            edit
        };
        let mut reference = None;
        for extra_private in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let (db, b) = open(root.path(), &[]);
            let mut public = tagged(10, &allowed);
            let mut changes = vec![public.clone(), tagged(11, &Default::default())];
            if extra_private {
                changes.push(tagged(30, &forbidden));
            }
            let first = db
                .apply_batch(
                    WriteBatch {
                        changes,
                        ..Default::default()
                    },
                    opts(&b),
                )
                .await
                .unwrap();
            let mut m = member(12, b"copied term");
            m.change = tagged(12, &allowed);
            let request = command(&db, &b, "40-tags", vec![m.clone()]).await;
            let both = db.commit_rdf(request).await.unwrap().commit;
            public.kind = ChangeKind::Retract;
            let without_native = native(&db, &b, public).await.unwrap();
            m.change.kind = ChangeKind::Retract;
            let request = command(&db, &b, "remove-40-tags", vec![m]).await;
            let last = db.commit_rdf(request).await.unwrap().commit;
            let check = async |db: &LocalStorage| {
                let mut log = Vec::new();
                for (epoch, expected) in [
                    (first, vec![10, 11]),
                    (both, vec![10, 11, 12]),
                    (without_native, vec![11, 12]),
                    (last, vec![11]),
                ] {
                    for privileged in [false, true] {
                        let ctx = AuthContext {
                            snapshot: view(&b, epoch),
                            namespace: "rdf".into(),
                            principal: "reader".into(),
                            policy_tags: if privileged {
                                forbidden.clone()
                            } else {
                                allowed.clone()
                            },
                        };
                        let ids = visible(db.rdf_scope_candidates(&ctx).await.unwrap())
                            .await
                            .into_iter()
                            .map(|id| id.sequence())
                            .collect::<Vec<_>>();
                        let mut expected = expected.clone();
                        if privileged && extra_private {
                            expected.push(30);
                        }
                        assert_eq!(ids, expected);
                        if !privileged {
                            log.push(ids);
                        }
                    }
                }
                log
            };
            let before = check(&db).await;
            if let Some(reference) = &reference {
                assert_eq!(&before, reference);
            }
            reference = Some(before.clone());
            // This is a disposable store. Remove the two reconstructible lookup
            // tables to exercise native and RDF upgrade paths from canonical SPO.
            for name in ["rdf-scope-native-v2", "rdf-scope-members-v2"] {
                let ks = db
                    .db
                    .keyspace(name, fjall::KeyspaceCreateOptions::default)
                    .unwrap();
                let mut batch = db.batch();
                for row in ks.iter() {
                    batch.remove(&ks, row.key().unwrap());
                }
                crate::persist(batch).unwrap();
            }
            drop(db);
            let reopened = LocalStorage::open(root.path(), []).unwrap();
            assert_eq!(check(&reopened).await, before);
        }
        eprintln!(
            "caller_tags=40 hidden_additional_tag=1 domains=2 epochs=4 reopen_states=2 paired_stores=2 checked_cells=32 differences=0"
        );
    });
}
#[test]
fn empty_rdf_graph_persists_only_the_receipt() {
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let (db, b) = open(dir.path(), &[]);
        let e = native(&db, &b, row(9)).await.unwrap();
        let command = command(&db, &b, "empty", vec![]).await;
        let key = command.action.key.clone();
        let hash = command.action.request_hash;
        let mut orphan = command.clone();
        orphan.texts.insert(1, TEXT.into());
        assert!(db.commit_rdf(orphan).await.is_err());
        assert!(db.lookup_rdf_receipt(&key, hash).await.unwrap().is_none());
        let receipt = db.commit_rdf(command.clone()).await.unwrap();
        assert_eq!(receipt.commit, e);
        assert_eq!(db.commit_rdf(command.clone()).await.unwrap(), receipt);
        let mut other = command;
        other.action.request_hash = [7; 32];
        assert!(matches!(
            db.commit_rdf(other).await,
            Err(Error::IdempotencyConflict)
        ));
        drop(db);
        let (db, b) = open(dir.path(), &[]);
        assert_eq!(
            db.lookup_rdf_receipt(&key, hash).await.unwrap(),
            Some(receipt)
        );
        assert_eq!(db.branch_version(&b).await.unwrap().head, e);
        assert!(
            db.next_rdf_stated_commit(&b, Some(e), e)
                .await
                .unwrap()
                .is_none()
        );
        assert!(db.lookup_text_id(&b, TEXT).await.unwrap().is_none());
        assert_eq!(marker(&db), 1);
    });
}
#[test]
fn mixed_native_and_independent_members_survive_fork_and_bundle() {
    block_on(async {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let (db, b) = open(src.path(), &[P]);
        let e1 = native(&db, &b, row(1)).await.unwrap();
        assert_eq!(marker(&db), 1);
        let a = member(2, b"01^^integer/public");
        let mut h = member(3, b"1^^integer/secret");
        h.change.fact.handle.policy_tags = BTreeSet::from(["secret".into()]).into();
        let req = command(&db, &b, "add", vec![a.clone(), h.clone()]).await;
        let e2 = db.commit_rdf(req.clone()).await.unwrap().commit;
        assert_eq!(db.commit_rdf(req).await.unwrap().commit, e2);
        assert_eq!(marker(&db), 3);
        assert_rows(&db, &b, e1, &[1]).await;
        assert_rows(&db, &b, e2, &[1, 2, 3]).await;
        assert!(matches!(
            db.next_stated_commit(&b, Some(e1), e2).await,
            Err(Error::Unsupported { .. })
        ));
        let journal = db
            .next_rdf_stated_commit(&b, Some(e1), e2)
            .await
            .unwrap()
            .unwrap();
        assert!(journal.native.changes.is_empty());
        assert_eq!(journal.members[0].terms, a.terms);
        assert_eq!(journal.members[1].terms, h.terms);
        let e3 = native(&db, &b, row(4)).await.unwrap();
        assert_rows(&db, &b, e3, &[4, 2, 3]).await;
        let mut dead = row(4);
        dead.kind = ChangeKind::Retract;
        let e4 = native(&db, &b, dead).await.unwrap();
        assert_rows(&db, &b, e4, &[2, 3]).await;
        let mut del = h.clone();
        del.change.kind = ChangeKind::Retract;
        let req = command(&db, &b, "withdraw-secret", vec![del]).await;
        let e5 = db.commit_rdf(req).await.unwrap().commit;
        assert_rows(&db, &b, e5, &[2]).await;
        assert!(matches!(
            native(&db, &b, row(3)).await,
            Err(Error::PermissionDenied)
        ));
        let fork = BranchName {
            tenant: b.tenant,
            name: "fork".into(),
        };
        db.create_branch(&b, &fork).await.unwrap();
        let verify = async |db: &LocalStorage, b: &BranchName| {
            for (e, ids) in [
                (e1, &[1u64][..]),
                (e2, &[1, 2, 3]),
                (e3, &[2, 3, 4]),
                (e4, &[2, 3]),
                (e5, &[2]),
            ] {
                assert_rows(db, b, e, ids).await;
            }
            let ids = [a.change.fact.handle.id, h.change.fact.handle.id];
            let data = db.rdf_members(&view(b, e2), &ids).await.unwrap();
            assert_eq!(data[0].as_ref().unwrap().terms, a.terms);
            assert_eq!(data[1].as_ref().unwrap().terms, h.terms);
            assert_eq!(
                db.decision_facts(&view(b, e2), &ids).await.unwrap().len(),
                2
            );
        };
        verify(&db, &fork).await;
        let limits = BundleLimits {
            max_objects: 128,
            max_bytes: 16 << 20,
            max_chunk_bytes: 65536,
        };
        let m = db
            .export_bundle(&db.branch_version(&b).await.unwrap(), limits)
            .await
            .unwrap();
        let (other, d) = open(dst.path(), &[P]);
        let target = other.branch_version(&d).await.unwrap();
        for object in &m.objects {
            for offset in (0..object.length).step_by(65536) {
                let size = (object.length - offset).min(65536) as u32;
                let bytes = db
                    .read_bundle_chunk(&m.source, object, offset, size)
                    .await
                    .unwrap();
                other
                    .stage_bundle_chunk(
                        &target,
                        &m,
                        BundleChunk {
                            digest: object.digest,
                            offset,
                            bytes,
                        },
                        limits,
                    )
                    .await
                    .unwrap();
            }
        }
        other.import_bundle(&target, &m, limits).await.unwrap();
        drop(other);
        drop(db);
        drop(src);
        let (other, d) = open(dst.path(), &[P]);
        verify(&other, &d).await;
        assert_eq!(marker(&other), 3);
        let saved = other
            .lookup_rdf_receipt(&key(&d, "add"), *blake3::hash(b"add").as_bytes())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.commit, e2);
    })
}
#[test]
fn managed_and_native_identity_collisions_are_atomic() {
    block_on(async {
        let root = tempfile::tempdir().unwrap();
        let (db, b) = open(root.path(), &[]);
        native(&db, &b, row(1)).await.unwrap();
        let mut req = command(&db, &b, "collision", vec![member(1, b"id reused")]).await;
        req.texts
            .insert(first_id(fingerprint(TEXT)), TEXT.to_owned());
        assert!(matches!(
            db.commit_rdf(req).await,
            Err(Error::PermissionDenied)
        ));
        let mut req = command(&db, &b, "resource", vec![member(2, b"new")]).await;
        req.fresh_nodes.insert(req.members[0].change.fact.subject);
        assert!(matches!(
            db.commit_rdf(req).await,
            Err(Error::PermissionDenied)
        ));
        let v = db.branch_version(&b).await.unwrap();
        let mut model = ontobase_metamodel::OntologyDefinition::new(1, 1);
        model.tbox.predicates.insert(
            8,
            ontobase_metamodel::Property {
                name: "state".into(),
                datatype: ontobase_metamodel::Datatype::Int64,
                domain: None,
                range: None,
            },
        );
        model.functional_at_time.insert(8);
        db.publish_schema(&v, model.to_bytes().unwrap().into())
            .await
            .unwrap();
        let v = db.branch_version(&b).await.unwrap();
        let mut managed = member(3, b"managed");
        managed.change.fact.predicate = PredId::new(8);
        let mut req = command(&db, &b, "mixed", vec![member(2, b"new"), managed]).await;
        req.texts
            .insert(first_id(fingerprint(TEXT)), TEXT.to_owned());
        assert!(db.commit_rdf(req).await.is_err());
        assert_eq!(db.branch_version(&b).await.unwrap().head, v.head);
        assert_eq!(db.lookup_text_id(&b, TEXT).await.unwrap(), None);
        assert_eq!(marker(&db), 1);
    })
}
#[test]
fn first_member_crash_fences_format_terms_dictionary_journal_and_receipt() {
    const PATH: &str = "ONTOBASE_TEST_WAL_DIRECTORY";
    if let Some(path) = std::env::var_os(PATH) {
        block_on(async {
            let (db, b) = open(Path::new(&path), &[]);
            let mut m = member(2, b"lexical, datatype, source");
            m.change.fact.object = EncodedValue::dict_ref(first_id(fingerprint(TEXT)));
            let mut req = command(&db, &b, "first", vec![m]).await;
            req.texts
                .insert(first_id(fingerprint(TEXT)), TEXT.to_owned());
            db.commit_rdf(req).await.unwrap();
        });
        panic!("expected WAL interruption")
    }
    for (cut, code, committed) in [("before", 71, false), ("after", 72, true)] {
        let dir = tempfile::tempdir().unwrap();
        block_on(async {
            let (db, b) = open(dir.path(), &[]);
            native(&db, &b, row(1)).await.unwrap();
            assert_eq!(marker(&db), 1);
        });
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "rdf_tests::first_member_crash_fences_format_terms_dictionary_journal_and_receipt",
                "--nocapture",
            ])
            .env(PATH, dir.path())
            .env("ONTOBASE_TEST_WAL_CUT", cut)
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(code),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        block_on(async {
            let (db, b) = open(dir.path(), &[]);
            let e = db.branch_version(&b).await.unwrap().head;
            assert_eq!(e.0, if committed { 2 } else { 1 });
            assert_eq!(marker(&db), if committed { 3 } else { 1 });
            assert_eq!(
                db.lookup_text_id(&b, TEXT).await.unwrap().is_some(),
                committed
            );
            let data = db
                .rdf_members(&view(&b, e), &[FactId::new(1, 2).unwrap()])
                .await
                .unwrap();
            assert_eq!(data[0].is_some(), committed);
            let j = db
                .next_rdf_stated_commit(&b, Some(CommitEpoch(1)), e)
                .await
                .unwrap();
            assert_eq!(
                j.as_ref().map(|j| (j.native.epoch, j.members.len())),
                committed.then_some((e, 1))
            );
            let receipt = db
                .lookup_rdf_receipt(&key(&b, "first"), *blake3::hash(b"first").as_bytes())
                .await
                .unwrap();
            assert_eq!(receipt.map(|r| r.commit), committed.then_some(e));
        });
        if let Some(old) = std::env::var_os("ONTOBASE_V02_CLI") {
            let output = Command::new(old)
                .arg("--db")
                .arg(dir.path())
                .arg("serve")
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert_eq!(
                output.status.success(),
                !committed,
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            if committed {
                assert!(String::from_utf8_lossy(&output.stderr).contains("pos_predicates"));
            }
            eprintln!(
                "baseline=v0.2.0 native-only={} reader_exit={:?}",
                !committed,
                output.status.code()
            );
        }
        eprintln!(
            "cut={cut} child_exit={code} member_dictionary_receipt_source_marker_atomic=true"
        );
    }
}
#[test]
fn independent_edges_remain_in_both_directions_across_native_compaction_and_revoke() {
    use ontobase_segment::{
        Direction,
        graph::{GraphBudget, SnapshotGraph},
    };
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let (db, b) = open(dir.path(), &[P]);
        let target = NodeId::Entity(EntityId::new(1, 200).unwrap());
        let mut n = row(1);
        n.fact.object = EncodedValue::node(target);
        let source = n.fact.subject;
        native(&db, &b, n.clone()).await.unwrap();
        db.compact(&b, CompactionOptions::default()).await.unwrap();
        let mut a = member(2, b"authorized node");
        a.change.fact.object = EncodedValue::node(target);
        let mut h = member(3, b"private node");
        h.change.fact.object = EncodedValue::node(target);
        h.change.fact.handle.policy_tags = BTreeSet::from(["secret".into()]).into();
        let req = command(&db, &b, "edge", vec![a.clone(), h.clone()]).await;
        let e = db.commit_rdf(req).await.unwrap().commit;
        let check = async |e: CommitEpoch, expected: &[u64]| {
            let graph = SnapshotGraph::open(
                &db,
                &db,
                view(&b, e),
                GraphBudget {
                    max_edges: 100,
                    max_nodes: 100,
                    max_segments: 8,
                },
            )
            .await
            .unwrap();
            let expected = expected
                .iter()
                .map(|&v| FactId::new(1, v).unwrap())
                .collect::<BTreeSet<_>>();
            for (focus, direction) in [(source, Direction::Out), (target, Direction::In)] {
                assert_eq!(
                    graph
                        .neighbors(focus, direction)
                        .unwrap()
                        .iter()
                        .map(|f| f.handle.id)
                        .collect::<BTreeSet<_>>(),
                    expected
                );
            }
        };
        check(e, &[1, 2, 3]).await;
        n.kind = ChangeKind::Retract;
        let e2 = native(&db, &b, n).await.unwrap();
        check(e2, &[2, 3]).await;
        h.change.kind = ChangeKind::Retract;
        let req = command(&db, &b, "remove-edge", vec![h]).await;
        let e3 = db.commit_rdf(req).await.unwrap().commit;
        check(e3, &[2]).await;
        db.compact(&b, CompactionOptions::default()).await.unwrap();
        check(db.branch_version(&b).await.unwrap().head, &[2]).await;
        check(e, &[1, 2, 3]).await;
    })
}

#[test]
fn shacl_validates_combined_member_candidate_before_wal() {
    use ontobase_metamodel::{
        Datatype, NodeShape, OntologyDefinition, PathStep, Property, PropertyShape,
    };
    block_on(async {
        let root = tempfile::tempdir().unwrap();
        let (db, b) = open(root.path(), &[]);
        let mut model = OntologyDefinition::new(1, 1);
        model.tbox.predicates.insert(
            P.get(),
            Property {
                name: "score".into(),
                datatype: Datatype::Int64,
                domain: None,
                range: None,
            },
        );
        let v = db.branch_version(&b).await.unwrap();
        model.cbox.shapes.push(NodeShape {
            id: "one-score".into(),
            target_nodes: vec![u64::from_be_bytes(row(1).fact.subject.to_be_bytes())],
            properties: vec![PropertyShape {
                path: vec![PathStep::Forward(P.get())],
                max_count: Some(1),
                ..Default::default()
            }],
            ..Default::default()
        });
        db.publish_schema(&v, model.to_bytes().unwrap().into())
            .await
            .unwrap();
        native(&db, &b, row(1)).await.unwrap();
        let a = member(2, b"01");
        let req = command(&db, &b, "same", vec![a.clone()]).await;
        db.commit_rdf(req).await.unwrap();
        let mut remove = row(1);
        remove.kind = ChangeKind::Retract;
        let e = native(&db, &b, remove).await.unwrap();
        let mut wrong = member(3, b"2");
        wrong.change.fact.object = EncodedValue::int64(2);
        let mut req = command(&db, &b, "violates", vec![wrong]).await;
        req.texts.insert(first_id(fingerprint(TEXT)), TEXT.into());
        let key = req.action.key.clone();
        let hash = req.action.request_hash;
        assert!(
            matches!(db.commit_rdf(req).await,Err(Error::ConstraintViolations{violations}) if violations.iter().any(|v|v.constraint=="maxCount"))
        );
        drop(db);
        let (db, b) = open(root.path(), &[]);
        assert_eq!(db.branch_version(&b).await.unwrap().head, e);
        assert!(db.lookup_rdf_receipt(&key, hash).await.unwrap().is_none());
        assert!(db.lookup_text_id(&b, TEXT).await.unwrap().is_none());
        assert!(
            db.rdf_members(&view(&b, e), &[a.change.fact.handle.id])
                .await
                .unwrap()[0]
                .is_some()
        );
    })
}

#[test]
fn scoped_liveness_is_snapshot_and_checkpoint_bounded_across_reopen() {
    block_on(async {
        let root = tempfile::tempdir().unwrap();
        let (db, b) = open(root.path(), &[]);
        let a = row(1).fact.subject;
        let secret = NodeId::Entity(EntityId::new(1, 3).unwrap());
        let e = db
            .apply_multimodal(
                Default::default(),
                MediaBatch {
                    nodes: vec![(a, true), (secret, false)],
                    fields: vec![],
                },
                opts(&b),
            )
            .await
            .unwrap();
        let f = db
            .apply_multimodal(
                Default::default(),
                MediaBatch {
                    nodes: vec![(a, false)],
                    fields: vec![],
                },
                opts(&b),
            )
            .await
            .unwrap();
        let old = db.branch(&b).unwrap();
        let mut batch = db.batch();
        for row in db.scoped_liveness.prefix(old.scope) {
            batch.remove(&db.scoped_liveness, row.key().unwrap());
        }
        crate::persist(batch).unwrap();
        drop(old);
        drop(db);
        let (db, b) = open(root.path(), &[]);
        for (p, c, result) in [
            (CommitEpoch(0), e, Some(true)),
            (e, f, Some(false)),
            (f, f, None),
        ] {
            let found = db.rdf_node_liveness(&view(&b, c), p, &[a]).await.unwrap();
            assert_eq!(found.get(&a).copied(), result);
            assert!(!found.contains_key(&secret));
        }
        assert_eq!(marker(&db), 1);
    })
}
