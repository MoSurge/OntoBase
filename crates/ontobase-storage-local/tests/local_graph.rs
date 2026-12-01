mod common;

use std::future::poll_fn;
use std::ops::Bound;
use std::sync::{Arc, Barrier};
use std::thread;

use common::TestDir;
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_segment::{
    Direction, SegmentReader,
    graph::{GraphBudget, SnapshotGraph, seal_graph},
};
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;

const GRAPH_BUDGET: GraphBudget = GraphBudget {
    max_nodes: 2048,
    max_edges: 20000,
    max_segments: 64,
};

struct GraphPolicy {
    hidden: SegmentId,
}

#[async_trait]
impl SecurityEvaluator for GraphPolicy {
    async fn historical_grants(
        &self,
        ctx: &AuthContext,
        facts: &[FactHandle],
    ) -> Result<HistoryGrants> {
        HistoryGrants::time_invariant(&self.filter_facts(ctx, facts).await?, facts.len())
    }
    async fn allowed_ordinals(&self, _: &AuthContext, id: SegmentId) -> Result<RoaringBitmap> {
        // The fixture seals a single local ordinal per segment.
        Ok((id != self.hidden).then_some(0).into_iter().collect())
    }
    async fn filter_facts(&self, ctx: &AuthContext, facts: &[FactHandle]) -> Result<RoaringBitmap> {
        Ok((0u32..)
            .zip(facts)
            .filter_map(|(i, f)| {
                (f.tenant == ctx.snapshot.branch.tenant
                    && f.namespace == ctx.namespace
                    && f.policy_tags.is_subset(&ctx.policy_tags))
                .then_some(i)
            })
            .collect())
    }
}

#[test]
fn authorized_adjacency_intersects_history_grants_and_hides_other_business_times() {
    struct Windows;
    #[async_trait]
    impl SecurityEvaluator for Windows {
        async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
            Ok((0..8).collect())
        }
        async fn filter_facts(
            &self,
            ctx: &AuthContext,
            facts: &[FactHandle],
        ) -> Result<RoaringBitmap> {
            let at = ctx.snapshot.valid_at.unwrap().0;
            Ok(if (8..12).contains(&at) || (15..18).contains(&at) {
                (0..facts.len() as u32).collect()
            } else {
                RoaringBitmap::new()
            })
        }
        async fn historical_grants(
            &self,
            ctx: &AuthContext,
            facts: &[FactHandle],
        ) -> Result<HistoryGrants> {
            assert_eq!(ctx.snapshot.valid_at, None);
            let windows = [(8, 12), (15, 18)]
                .map(|(a, b)| ValidInterval::new(TimestampNs(a), Some(TimestampNs(b))).unwrap());
            Ok(HistoryGrants::new(vec![windows.to_vec(); facts.len()]))
        }
    }
    let dir = TestDir::new();
    let db = LocalStorage::open(&dir.path, []).unwrap();
    block_on(async {
        let branch = db.ensure_main(TenantId(1)).unwrap();
        let first = edge(&branch, 2, ChangeKind::Insert, Some(16));
        let focus = first.fact.subject;
        write(&db, &branch, 0, first).await.unwrap();
        seal_graph(&db, &db, &branch, CommitEpoch(2), 8, &[], GRAPH_BUDGET)
            .await
            .unwrap();
        write(
            &db,
            &branch,
            2,
            edge(&branch, 3, ChangeKind::Insert, Some(16)),
        )
        .await
        .unwrap();
        for (at, expected) in [
            (None, vec![(10, 12), (10, 12), (15, 16), (15, 16)]),
            (Some(11), vec![(11, 12), (11, 12)]),
            (Some(13), vec![]),
        ] {
            let snapshot = SnapshotView {
                branch: branch.clone(),
                commit: CommitEpoch(3),
                valid_at: at.map(TimestampNs),
            };
            let ctx = AuthContext {
                snapshot: snapshot.clone(),
                principal: "user".into(),
                namespace: "local-graph".into(),
                policy_tags: PolicyTagSet::new(),
            };
            let graph = SnapshotGraph::open(&db, &db, snapshot, GRAPH_BUDGET)
                .await
                .unwrap();
            let mut actual = graph
                .authorized_neighbors(focus, Direction::Out, &ctx, &Windows)
                .await
                .unwrap()
                .into_iter()
                .map(|r| (r.valid.start().0, r.valid.end().unwrap().0))
                .collect::<Vec<_>>();
            actual.sort();
            assert_eq!(actual, expected);
        }
    });
}

#[test]
fn authorization_checks_both_endpoints_and_fact_tags_across_sealed_and_hot_edges() {
    let dir = TestDir::new();
    let db = LocalStorage::open(&dir.path, []).unwrap();
    block_on(async {
        let branch = db.ensure_main(TenantId(9)).unwrap();
        let node = |n| NodeId::Entity(EntityId::new(9, n).unwrap());
        let mut guarded = edge(&branch, 2, ChangeKind::Insert, None);
        guarded.fact.handle.policy_tags = Arc::new(PolicyTagSet::from(["staff".into()]));
        guarded.fact.handle.trust = TrustTier::ExternalUntrusted;
        write(&db, &branch, 0, guarded.clone()).await.unwrap();
        write(&db, &branch, 1, edge(&branch, 3, ChangeKind::Insert, None))
            .await
            .unwrap();
        let sealed = seal_graph(&db, &db, &branch, CommitEpoch(3), 1, &[], GRAPH_BUDGET)
            .await
            .unwrap();
        guarded.fact.object = EncodedValue::node(node(4));
        guarded.fact.handle.id = FactId::new(9, 4).unwrap();
        write(&db, &branch, 3, guarded).await.unwrap();
        write(&db, &branch, 4, edge(&branch, 5, ChangeKind::Insert, None))
            .await
            .unwrap();
        let snapshot = SnapshotView {
            branch,
            commit: CommitEpoch(5),
            valid_at: None,
        };
        let policy = GraphPolicy {
            hidden: sealed.segments[2],
        };
        let graph = SnapshotGraph::open(&db, &db, snapshot.clone(), GRAPH_BUDGET)
            .await
            .unwrap();
        let mut ctx = AuthContext {
            snapshot,
            principal: "user".into(),
            namespace: "local-graph".into(),
            policy_tags: PolicyTagSet::new(),
        };
        let visible = graph
            .authorized_neighbors(node(1), Direction::Out, &ctx, &policy)
            .await
            .unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].object, EncodedValue::node(node(5)));
        ctx.policy_tags.insert("staff".into());
        let visible = graph
            .authorized_neighbors(node(1), Direction::Out, &ctx, &policy)
            .await
            .unwrap();
        assert_eq!(visible.len(), 3);
        assert_eq!(
            visible
                .iter()
                .filter(|f| f.handle.trust == TrustTier::ExternalUntrusted)
                .count(),
            2
        );
        assert!(
            graph
                .authorized_neighbors(node(3), Direction::In, &ctx, &policy)
                .await
                .unwrap()
                .is_empty()
        );
        ctx.snapshot.commit = CommitEpoch(1);
        assert!(matches!(
            graph
                .authorized_neighbors(node(1), Direction::Out, &ctx, &policy)
                .await,
            Err(Error::PermissionDenied)
        ));
    });
}

async fn compare_spo(db: &LocalStorage, view: SnapshotView, focus: NodeId, dir: Direction) {
    let graph = SnapshotGraph::open(db, db, view.clone(), GRAPH_BUDGET)
        .await
        .unwrap();
    let mut actual = graph.neighbors(focus, dir).unwrap();
    let mut scan = db
        .scan_spo(
            SpoRange {
                start: Bound::Unbounded,
                end: Bound::Unbounded,
            },
            view,
        )
        .await
        .unwrap();
    let mut expected = Vec::new();
    while let Some(row) = poll_fn(|cx| scan.as_mut().poll_next(cx)).await {
        let f = row.unwrap().fact;
        if match dir {
            Direction::Out => f.subject == focus,
            Direction::In => f.object == EncodedValue::node(focus),
        } {
            expected.push(f);
        }
    }
    let sort = |r: &FactRecord| {
        (
            r.handle.kind as u8,
            r.subject,
            r.predicate,
            r.object.as_bytes().to_vec(),
            r.valid.start(),
        )
    };
    actual.sort_by_key(sort);
    expected.sort_by_key(sort);
    assert_eq!(actual.len(), expected.len());
    for (a, b) in actual.iter().zip(expected) {
        assert_eq!(
            (
                &a.handle,
                a.subject,
                a.predicate,
                a.object,
                a.valid,
                a.confidence,
                a.props_ref
            ),
            (
                &b.handle,
                b.subject,
                b.predicate,
                b.object,
                b.valid,
                b.confidence,
                b.props_ref
            )
        );
    }
}

#[test]
fn manifest_rejects_an_orphaned_cross_segment_edge_before_advancing_head() {
    let dir = TestDir::new();
    let db = LocalStorage::open(&dir.path, []).unwrap();
    block_on(async {
        let branch = db.ensure_main(TenantId(3)).unwrap();
        let fact = edge(&branch, 2, ChangeKind::Insert, None).fact;
        let target = NodeId::Entity(EntityId::new(3, 2).unwrap());
        let src = ontobase_segment::encode_segment(branch.tenant, &[(fact.subject, true)], &[fact])
            .unwrap();
        let dst = ontobase_segment::encode_segment(branch.tenant, &[(target, true)], &[]).unwrap();
        for segment in [&src, &dst] {
            db.import_segment(segment).await.unwrap();
        }
        let mut state = db.read_manifest(&branch, None).await.unwrap();
        let head = state.commit;
        state.commit = CommitEpoch(head.0 + 1);
        state.segments = Arc::from([src.id, dst.id]);
        assert!(
            db.commit_manifest(ManifestDelta {
                expected_head: head,
                next: state
            })
            .await
            .is_err()
        );
        assert_eq!(db.read_manifest(&branch, None).await.unwrap().commit, head);
    });
}

#[test]
fn cross_segment_in_out_and_l0_match_spo_across_time_and_reopen() {
    let dir = TestDir::new();
    block_on(async {
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let branch = db.ensure_main(TenantId(27)).unwrap();
        let node = |seq| NodeId::Entity(EntityId::new(branch.tenant.0, seq).unwrap());
        let view = |epoch, valid_at| SnapshotView {
            branch: branch.clone(),
            commit: CommitEpoch(epoch),
            valid_at,
        };
        let mut f = edge(&branch, 2, ChangeKind::Insert, None);
        f.fact.handle.trust = TrustTier::ExternalUntrusted;
        f.fact.handle.policy_tags = Arc::new(["protected".into()].into());
        write(&db, &branch, 0, f.clone()).await.unwrap();
        let mut next = edge(&branch, 3, ChangeKind::Insert, None);
        next.fact.subject = node(2);
        write(&db, &branch, 1, next.clone()).await.unwrap();
        let sealed = seal_graph(&db, &db, &branch, CommitEpoch(3), 1, &[], GRAPH_BUDGET)
            .await
            .unwrap();
        assert_eq!(sealed.segments.len(), 3);
        let graph = SnapshotGraph::open(&db, &db, view(3, None), GRAPH_BUDGET)
            .await
            .unwrap();
        let hit = graph.neighbors(node(1), Direction::Out).unwrap();
        assert_eq!(hit[0].handle.trust, TrustTier::ExternalUntrusted);
        assert_eq!(
            graph.neighbors(node(2), Direction::Out).unwrap()[0].object,
            EncodedValue::node(node(3))
        );
        f.fact.valid = ValidInterval::new(TimestampNs(10), Some(TimestampNs(20))).unwrap();
        write(&db, &branch, 3, f).await.unwrap();
        next.kind = ChangeKind::Retract;
        write(&db, &branch, 4, next).await.unwrap();
        write(&db, &branch, 5, edge(&branch, 4, ChangeKind::Insert, None))
            .await
            .unwrap();
        drop(db);
        let db = LocalStorage::open(&dir.path, []).unwrap();
        for snap in [
            view(2, None),
            view(3, None),
            view(4, Some(TimestampNs(20))),
            view(6, Some(TimestampNs(10))),
            view(6, None),
        ] {
            for n in 1..=4 {
                for direction in [Direction::In, Direction::Out] {
                    compare_spo(&db, snap.clone(), node(n), direction).await;
                }
            }
        }
        // An isolated node survives resealing after its incident edge was retracted.
        let reseal = seal_graph(&db, &db, &branch, CommitEpoch(7), 1, &[], GRAPH_BUDGET)
            .await
            .unwrap();
        let mut found = false;
        for &id in reseal.segments.iter() {
            let seg = db.open_segment(id).await.unwrap();
            let r = SegmentReader::open(&seg).unwrap();
            if let Some(ord) = r.ordinal(node(3)).unwrap() {
                assert!(r.is_alive(ord).unwrap());
                found = true;
            }
        }
        assert!(found);
        seal_graph(
            &db,
            &db,
            &branch,
            CommitEpoch(8),
            2,
            &[(node(2), false)],
            GRAPH_BUDGET,
        )
        .await
        .unwrap();
        let dead = SnapshotGraph::open(&db, &db, view(8, None), GRAPH_BUDGET)
            .await
            .unwrap();
        assert!(dead.neighbors(node(2), Direction::In).unwrap().is_empty());
        assert_eq!(graph.neighbors(node(2), Direction::In).unwrap().len(), 1);
    });
}

#[test]
fn ten_thousand_concurrent_mutations_leave_no_ghost_edges() {
    concurrent_graph_mutations(50);
}
#[test]
#[ignore = "100,000 concurrent graph mutations; run explicitly in release mode"]
fn hundred_thousand_concurrent_graph_mutations() {
    concurrent_graph_mutations(500);
}
fn concurrent_graph_mutations(rounds: u64) {
    let started = std::time::Instant::now();
    let dir = TestDir::new();
    let db = LocalStorage::open(&dir.path, []).unwrap();
    let branch = db.ensure_main(TenantId(41)).unwrap();
    let seed = edge(&branch, 2, ChangeKind::Insert, None);
    let focus = seed.fact.subject;
    block_on(write(&db, &branch, 0, seed)).unwrap();
    block_on(seal_graph(
        &db,
        &db,
        &branch,
        CommitEpoch(2),
        1,
        &[],
        GRAPH_BUDGET,
    ))
    .unwrap();
    let start = Barrier::new(3);
    let (send, receive) = std::sync::mpsc::channel();
    thread::scope(|s| {
        for writer in 0..2 {
            let send = send.clone();
            let db = &db;
            let branch = &branch;
            let start = &start;
            s.spawn(move || {
                start.wait();
                for round in 0..rounds {
                    let op = if round % 2 == 0 {
                        ChangeKind::Insert
                    } else {
                        ChangeKind::Retract
                    };
                    let changes = (0..100)
                        .map(|n| edge(branch, 10 + writer * 100 + n, op, None))
                        .collect();
                    let commit = block_on(db.apply_batch(
                        WriteBatch {
                            changes,
                            ..Default::default()
                        },
                        WriteOptions {
                            branch: branch.clone(),
                            expected_head: None,
                        },
                    ))
                    .unwrap();
                    if round % (rounds / 5) == 0 || round + 1 == rounds {
                        send.send(commit).unwrap();
                    }
                }
            });
        }
        drop(send);
        start.wait();
        for commit in receive {
            block_on(compare_spo(
                &db,
                SnapshotView {
                    branch: branch.clone(),
                    commit,
                    valid_at: None,
                },
                focus,
                Direction::Out,
            ));
        }
    });
    let head = block_on(db.read_manifest(&branch, None)).unwrap().commit;
    let graph = block_on(SnapshotGraph::open(
        &db,
        &db,
        SnapshotView {
            branch,
            commit: head,
            valid_at: None,
        },
        GRAPH_BUDGET,
    ))
    .unwrap();
    assert_eq!(head, CommitEpoch(2 + 2 * rounds));
    assert_eq!(graph.neighbors(focus, Direction::Out).unwrap().len(), 1);
    eprintln!(
        "{} graph mutations, 2 writers, 12 sampled snapshots matched SPO, final visible edges=1; elapsed={:?}",
        rounds * 200,
        started.elapsed()
    );
}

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
        // Upgrade a Sprint 2 branch that still references an opaque attachment.
        let upgraded = seal_graph(&db, &db, &branch, CommitEpoch(5), 1, &[], GRAPH_BUDGET)
            .await
            .unwrap();
        assert_eq!(upgraded.segments.len(), 2);
        compare_spo(
            &db,
            SnapshotView {
                branch,
                commit: upgraded.commit,
                valid_at: None,
            },
            NodeId::Entity(EntityId::new(4, 1).unwrap()),
            Direction::Out,
        )
        .await;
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
