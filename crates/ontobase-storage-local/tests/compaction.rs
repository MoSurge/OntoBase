mod common;

use std::{fs, ops::Bound, sync::Arc};

use common::TestDir;
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_segment::{
    Direction, SegmentReader, encode_segment,
    graph::{GraphBudget, SnapshotGraph},
    verify_graph_set,
};
use ontobase_storage_local::{LocalStorage, compaction::CompactionOptions};
use ontobase_traits::*;

const TENANT: TenantId = TenantId(17);
const BUDGET: GraphBudget = GraphBudget {
    max_segments: 8,
    max_nodes: 256,
    max_edges: 512,
};

fn options() -> CompactionOptions {
    CompactionOptions {
        target_segment_bytes: 1,
        ..Default::default()
    }
}

fn node(i: u64) -> NodeId {
    NodeId::Entity(EntityId::new(TENANT.0, i).unwrap())
}

fn edge(s: u64, o: u64, kind: ChangeKind) -> FactChange {
    FactChange {
        kind,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(TENANT.0, s * 128 + o).unwrap(),
                tenant: TENANT,
                namespace: "test".into(),
                kind: FactKind::Stated,
                trust: TrustTier::ExternalUntrusted,
                policy_tags: Arc::new(PolicyTagSet::from(["r".into()])),
            },
            subject: node(s),
            predicate: PredId::new(253),
            object: EncodedValue::node(node(o)),
            valid: ValidInterval::new(TimestampNs(-1), None).unwrap(),
            confidence: Confidence::from_bits(0x3800).unwrap(),
            props_ref: None,
        },
    }
}

async fn apply(
    db: &LocalStorage,
    branch: &BranchName,
    changes: Vec<FactChange>,
    nodes: Vec<(NodeId, bool)>,
) -> CommitEpoch {
    db.apply_multimodal(
        WriteBatch {
            changes,
            ..Default::default()
        },
        MediaBatch {
            nodes,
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

async fn graph(db: &LocalStorage, state: &SemanticSnapshot) -> SnapshotGraph {
    SnapshotGraph::open(
        db,
        db,
        SnapshotView {
            branch: state.branch.clone(),
            commit: state.commit,
            valid_at: None,
        },
        BUDGET,
    )
    .await
    .unwrap()
}

async fn verify_set(db: &LocalStorage, state: &SemanticSnapshot) {
    let mut files = Vec::new();
    for id in state.segments.iter() {
        files.push((*db.open_segment(*id).await.unwrap()).clone());
    }
    verify_graph_set(&files).unwrap();
}

#[test]
fn external_manifest_cannot_publish_nine_verified_local_segments() {
    block_on(async {
        let dir = TestDir::new();
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let branch = db.ensure_main(TENANT).unwrap();
        let mut ids = Vec::new();
        for i in 1..=9 {
            let segment = encode_segment(TENANT, &[(node(i), true)], &[]).unwrap();
            db.import_segment(&segment).await.unwrap();
            ids.push(segment.id);
        }
        let baseline = db.read_manifest(&branch, None).await.unwrap();
        let next = SemanticSnapshot {
            commit: CommitEpoch(1),
            segments: ids.into(),
            ..baseline.clone()
        };
        assert!(matches!(
            db.commit_manifest(ManifestDelta {
                expected_head: baseline.commit,
                next
            })
            .await,
            Err(Error::InvalidInput {
                field: "segments",
                ..
            })
        ));
        assert_eq!(
            db.read_manifest(&branch, None).await.unwrap().commit,
            baseline.commit
        );
    });
}

#[test]
fn rewrite_both_edge_owners_and_reuse_unopened_files_across_restart() {
    block_on(async {
        let dir = TestDir::new();
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let branch = db.ensure_main(TENANT).unwrap();
        let opts = options();
        apply(
            &db,
            &branch,
            vec![
                edge(1, 2, ChangeKind::Insert),
                edge(2, 5, ChangeKind::Insert),
            ],
            (1..=6).map(|i| (node(i), true)).collect(),
        )
        .await;
        let first = db.compact(&branch, opts).await.unwrap();
        assert_eq!(
            (first.read_segments, first.written_segments, first.migrated),
            (0, 6, false)
        );
        let old = first.snapshot;
        drop(db);
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let scans = db.full_spo_scans();
        let mut changed = edge(1, 2, ChangeKind::Insert);
        changed.fact.handle.trust = TrustTier::UserDirect;
        changed.fact.valid = ValidInterval::new(TimestampNs(-1), Some(TimestampNs(4))).unwrap();
        apply(&db, &branch, vec![changed], Vec::new()).await;
        // Remove the *unchanged* far endpoint of 2 -> 5. Its cross-boundary
        // edge still has to pass validation without opening file 5.
        let id = old.segments[4];
        let path = dir
            .path
            .join("segments")
            .join(format!("{}.oseg", blake3::Hash::from_bytes(id.0).to_hex()));
        let hidden = path.with_extension("inaccessible");
        fs::rename(&path, &hidden).unwrap();
        let next = db.compact(&branch, opts).await;
        fs::rename(&hidden, &path).unwrap();
        let next = next.unwrap();
        assert_eq!(
            (
                next.read_segments,
                next.written_segments,
                next.reused_segments
            ),
            (2, 2, 4)
        );
        assert_eq!(&next.snapshot.segments[2..], &old.segments[2..]);
        assert_eq!(db.full_spo_scans(), scans);
        verify_set(&db, &next.snapshot).await;
        let old_graph = graph(&db, &old).await;
        let new_graph = graph(&db, &next.snapshot).await;
        for (n, d) in [(1, Direction::Out), (2, Direction::In)] {
            let historical = old_graph.neighbors(node(n), d).unwrap();
            let updated = new_graph.neighbors(node(n), d).unwrap();
            assert_eq!(historical[0].handle.trust, TrustTier::ExternalUntrusted);
            assert_eq!(historical[0].valid.end(), None);
            assert_eq!(updated[0].handle.trust, TrustTier::UserDirect);
            assert_eq!(updated[0].valid.end(), Some(TimestampNs(4)));
        }
        let before = db.full_spo_scans();
        drop(
            db.scan_spo(
                SpoRange {
                    start: Bound::Unbounded,
                    end: Bound::Unbounded,
                },
                SnapshotView {
                    branch,
                    commit: next.snapshot.commit,
                    valid_at: None,
                },
            )
            .await
            .unwrap(),
        );
        assert_eq!(db.full_spo_scans(), before + 1);
    });
}

#[test]
fn level_promotion_bounds_live_manifest_and_branch_forks_keep_history() {
    block_on(async {
        let dir = TestDir::new();
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let branch = db.ensure_main(TENANT).unwrap();
        apply(
            &db,
            &branch,
            vec![edge(1, 8, ChangeKind::Insert)],
            (1..=8).map(|i| (node(i), true)).collect(),
        )
        .await;
        let backend: &dyn StorageBackend = &db;
        let initial = backend.compact(&branch, options()).await.unwrap().snapshot;
        let fork = BranchName {
            tenant: TENANT,
            name: "fork".into(),
        };
        db.create_branch(&branch, &fork).await.unwrap();
        let scans = db.full_spo_scans();
        for i in 9..30 {
            apply(
                &db,
                &fork,
                vec![edge(i - 1, i, ChangeKind::Insert)],
                Vec::new(),
            )
            .await;
            let result = db.compact(&fork, options()).await.unwrap();
            assert!(!result.migrated);
            assert_eq!(result.snapshot.segments.len(), 8);
            assert!(result.reused_segments > 0);
            verify_set(&db, &result.snapshot).await;
        }
        assert_eq!(db.full_spo_scans(), scans);
        assert_eq!(
            db.read_manifest(&branch, None).await.unwrap().segments,
            initial.segments
        );
        assert!(
            graph(&db, &initial)
                .await
                .neighbors(node(8), Direction::Out)
                .unwrap()
                .is_empty()
        );
        let before = db.read_manifest(&fork, None).await.unwrap();
        apply(
            &db,
            &fork,
            vec![edge(1, 8, ChangeKind::Retract)],
            Vec::new(),
        )
        .await;
        let after = db.compact(&fork, options()).await.unwrap().snapshot;
        assert_eq!(
            graph(&db, &before)
                .await
                .neighbors(node(1), Direction::Out)
                .unwrap()
                .len(),
            1
        );
        assert!(
            graph(&db, &after)
                .await
                .neighbors(node(1), Direction::Out)
                .unwrap()
                .is_empty()
        );
    });
}

#[test]
fn imported_graph_without_hot_facts_survives_layout_bootstrap() {
    block_on(async {
        let dir = TestDir::new();
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let branch = db.ensure_main(TENANT).unwrap();
        let f = edge(2, 4, ChangeKind::Insert).fact;
        let old = encode_segment(
            TENANT,
            &[(node(2), true), (node(4), true), (node(5), false)],
            &[f],
        )
        .unwrap();
        db.import_segment(&old).await.unwrap();
        let mut state = db.read_manifest(&branch, None).await.unwrap();
        state.commit = CommitEpoch(1);
        state.segments = Arc::new([old.id]);
        db.commit_manifest(ManifestDelta {
            expected_head: CommitEpoch(0),
            next: state,
        })
        .await
        .unwrap();
        let scans = db.full_spo_scans();
        let result = db.compact(&branch, options()).await.unwrap();
        assert!(result.migrated);
        assert_eq!(db.full_spo_scans(), scans);
        verify_set(&db, &result.snapshot).await;
        let loaded = graph(&db, &result.snapshot).await;
        assert_eq!(loaded.neighbors(node(2), Direction::Out).unwrap().len(), 1);
        let archived = db.open_segment(result.snapshot.segments[2]).await.unwrap();
        assert!(
            !SegmentReader::open(&archived)
                .unwrap()
                .is_alive(LocalOrdinal(0))
                .unwrap()
        );
        let result = db.compact(&branch, options()).await.unwrap();
        assert_eq!(
            (
                result.read_segments,
                result.written_segments,
                result.migrated
            ),
            (0, 0, false)
        );
        assert_eq!(db.full_spo_scans(), scans);
        apply(&db, &branch, vec![edge(2, 4, ChangeKind::Retract)], vec![]).await;
        let current = db.read_manifest(&branch, None).await.unwrap();
        assert!(
            graph(&db, &current)
                .await
                .neighbors(node(2), Direction::Out)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            graph(&db, &result.snapshot)
                .await
                .neighbors(node(4), Direction::In)
                .unwrap()
                .len(),
            1
        );
    });
}

#[test]
fn only_v1_journal_gaps_migrate_and_retractions_survive_the_cut() {
    block_on(async {
        for version in [1, 2] {
            let dir = TestDir::new();
            let db = LocalStorage::open(&dir.path, []).unwrap();
            let branch = db.ensure_main(TENANT).unwrap();
            apply(&db, &branch, vec![edge(1, 2, ChangeKind::Insert)], vec![]).await;
            let initial = db.compact(&branch, options()).await.unwrap().snapshot;
            let cut = apply(
                &db,
                &branch,
                vec![
                    edge(1, 2, ChangeKind::Retract),
                    edge(2, 3, ChangeKind::Insert),
                ],
                vec![],
            )
            .await;
            drop(db);
            // Construct the physical Sprint 3 history record, which predates
            // the paired journal row; a v2 record missing the row is damage.
            {
                let raw = fjall::Database::builder(&dir.path).open().unwrap();
                let histories = raw
                    .keyspace("manifests", fjall::KeyspaceCreateOptions::default)
                    .unwrap();
                let journal = raw
                    .keyspace("change-journal-v1", fjall::KeyspaceCreateOptions::default)
                    .unwrap();
                let key = [
                    TENANT.0.to_be_bytes().as_slice(),
                    &1u64.to_be_bytes(),
                    &cut.0.to_be_bytes(),
                ]
                .concat();
                let mut value = histories.get(&key).unwrap().unwrap().to_vec();
                value[0] = version;
                let mut batch = raw.batch().durability(Some(fjall::PersistMode::SyncAll));
                batch.insert(&histories, &key, value);
                batch.remove(&journal, &key);
                batch.commit().unwrap();
            }
            let db = LocalStorage::open(&dir.path, []).unwrap();
            let scans = db.full_spo_scans();
            let next = db.compact(&branch, options()).await;
            if version == 2 {
                assert!(matches!(next, Err(Error::Backend { .. })));
                assert_eq!(db.full_spo_scans(), scans);
                assert_eq!(db.read_manifest(&branch, None).await.unwrap().commit, cut);
            } else {
                let next = next.unwrap();
                assert!(next.migrated);
                assert_eq!(db.full_spo_scans(), scans + 1);
                let old = graph(&db, &initial).await;
                let migrated = graph(&db, &next.snapshot).await;
                assert_eq!(old.neighbors(node(1), Direction::Out).unwrap().len(), 1);
                assert!(
                    migrated
                        .neighbors(node(1), Direction::Out)
                        .unwrap()
                        .is_empty()
                );
                assert_eq!(migrated.neighbors(node(3), Direction::In).unwrap().len(), 1);
                let scans = db.full_spo_scans();
                assert!(!db.compact(&branch, options()).await.unwrap().migrated);
                assert_eq!(db.full_spo_scans(), scans);
            }
        }
    });
}
