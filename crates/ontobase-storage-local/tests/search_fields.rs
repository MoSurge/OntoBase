mod common;

use common::TestDir;
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_segment::{graph::GraphBudget, search::SnapshotSearch, vector::SearchBudget};
use ontobase_storage_local::{LocalStorage, compaction::CompactionOptions};
use ontobase_traits::*;

const PRED: PredId = PredId::new(40);
const MODEL: u32 = 3;

struct AllFields;

// Simulate an injected catalog returning a manifest that bypassed the local
// publisher. Other operations use the real test database.
struct ReadOverride<'a>(&'a LocalStorage, SemanticSnapshot);
#[async_trait]
impl CatalogControlPlane for ReadOverride<'_> {
    async fn read_manifest(
        &self,
        _: &BranchName,
        _: Option<CommitEpoch>,
    ) -> Result<SemanticSnapshot> {
        Ok(self.1.clone())
    }
    fn current_tbox(&self, t: TenantId, b: &BranchName) -> Result<std::sync::Arc<ImmutableTBox>> {
        self.0.current_tbox(t, b)
    }
    async fn commit_manifest(&self, d: ManifestDelta) -> Result<SemanticSnapshot> {
        self.0.commit_manifest(d).await
    }
    async fn create_branch(&self, b: &BranchName, n: &BranchName) -> Result<BranchMeta> {
        self.0.create_branch(b, n).await
    }
}
#[async_trait]
impl SecurityEvaluator for AllFields {
    async fn historical_grants(
        &self,
        ctx: &AuthContext,
        facts: &[FactHandle],
    ) -> Result<HistoryGrants> {
        HistoryGrants::time_invariant(&self.filter_facts(ctx, facts).await?, facts.len())
    }
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Ok((0..8).collect())
    }
    async fn filter_facts(&self, _: &AuthContext, facts: &[FactHandle]) -> Result<RoaringBitmap> {
        Ok((0..u32::try_from(facts.len()).unwrap()).collect())
    }
}

fn subject() -> NodeId {
    // Reuse the exact node key in both tenants so the key cannot provide isolation.
    NodeId::Entity(EntityId::new(0, 1).unwrap())
}

#[test]
fn hybrid_manifests_reject_shared_owners_at_publication_and_injected_catalog_read() {
    block_on(async {
        let dir = TestDir::new();
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let main = db.ensure_main(TenantId(1)).unwrap();
        let make = |ids: &[u64]| {
            let nodes = ids
                .iter()
                .map(|&id| (NodeId::Entity(EntityId::new(0, id).unwrap()), true))
                .collect::<Vec<_>>();
            ontobase_segment::encode_segment(main.tenant, &nodes, &[]).unwrap()
        };
        let left = make(&[1, 5]);
        let shared = make(&[1, 3]);
        let interleaved = make(&[2, 4]);
        // Read compatibility for existing graph-only sets with consistent
        // duplicate node owners. Interleaving ranges alone is also valid.
        ontobase_segment::verify_graph_set(&[left.clone(), shared.clone()]).unwrap();
        let hybrid =
            ontobase_segment::search_fields::seal(left, &fields(&main, PRED, MODEL, 1, 0, None))
                .unwrap();
        ontobase_segment::verify_graph_set(&[hybrid.clone(), interleaved.clone()]).unwrap();
        for f in [&hybrid, &shared, &interleaved] {
            db.import_segment(f).await.unwrap();
        }
        let state = db.read_manifest(&main, None).await.unwrap();
        let mut proposed = SemanticSnapshot {
            segments: [hybrid.id, shared.id].into(),
            ..state.clone()
        };
        let result = db
            .commit_manifest(ManifestDelta {
                expected_head: state.commit,
                next: SemanticSnapshot {
                    commit: CommitEpoch(1),
                    ..proposed.clone()
                },
            })
            .await;
        assert!(matches!(result, Err(Error::Backend { .. })));
        assert_eq!(
            db.read_manifest(&main, None).await.unwrap().commit,
            state.commit
        );
        let ctx = AuthContext {
            snapshot: SnapshotView {
                branch: main,
                commit: state.commit,
                valid_at: None,
            },
            principal: "reader".into(),
            namespace: "docs".into(),
            policy_tags: Default::default(),
        };
        let budget = GraphBudget {
            max_nodes: 8,
            max_edges: 8,
            max_segments: 2,
        };
        let result = SnapshotSearch::open(
            &db,
            &ReadOverride(&db, proposed.clone()),
            &AllFields,
            &ctx,
            budget,
        )
        .await;
        assert!(matches!(result, Err(Error::Backend { .. })));
        proposed.segments = [hybrid.id, interleaved.id].into();
        let search =
            SnapshotSearch::open(&db, &ReadOverride(&db, proposed), &AllFields, &ctx, budget)
                .await
                .unwrap();
        assert_revisions(&search, PRED, MODEL, &[(1, 0, None)]);
    });
}

#[test]
fn direct_vector_work_limits_each_segment_and_l0_independently() {
    block_on(async {
        let dir = TestDir::new();
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let main = db.ensure_main(TenantId(1)).unwrap();
        let one = SearchBudget {
            max_scores: 1,
            max_rerank: 1,
            max_links: 0,
        };
        let none = SearchBudget {
            max_scores: 0,
            max_rerank: 0,
            max_links: 0,
        };
        let verify_budget = |index: &SnapshotSearch| {
            assert!(index.vectors(PRED, MODEL, &[0., 0.], 1, one).is_err());
            assert!(index.vectors(PRED, MODEL, &[0., 0.], 1, none).is_err());
            assert!(
                index
                    .vectors(
                        PRED,
                        MODEL,
                        &[0., 0.],
                        2,
                        SearchBudget {
                            max_scores: 4,
                            ..one
                        }
                    )
                    .is_err()
            );
            assert!(
                index
                    .vectors(PRED, MODEL, &[0., 0.], 0, none)
                    .unwrap()
                    .is_empty()
            );
        };
        let updates = [(1, 0), (2, 10)]
            .into_iter()
            .flat_map(|(r, start)| fields(&main, PRED, MODEL, r, start, None))
            .collect();
        let first = write(&db, &main, updates, true).await.unwrap();
        verify_budget(&snapshot(&db, &main, first, None).await);
        let sealed = db
            .compact(&main, CompactionOptions::default())
            .await
            .unwrap()
            .snapshot;
        verify_budget(&snapshot(&db, &main, sealed.commit, None).await);
        // One overridden interval leaves one eligible vector in each source.
        let latest = write(
            &db,
            &main,
            fields(&main, PRED, MODEL, 3, 0, None).to_vec(),
            false,
        )
        .await
        .unwrap();
        let hits = snapshot(&db, &main, latest, None)
            .await
            .vectors(PRED, MODEL, &[0., 0.], 1, one)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].fact.handle.id.sequence(), 2);
    });
}

fn fields(
    branch: &BranchName,
    predicate: PredId,
    model_id: u32,
    revision: u32,
    start: i64,
    end: Option<i64>,
) -> [FieldChange; 2] {
    let fact = FactRecord {
        handle: FactHandle {
            tenant: branch.tenant,
            id: FactId::new(0, revision.into()).unwrap(),
            kind: FactKind::Stated,
            trust: TrustTier::ExternalUntrusted,
            namespace: "docs".into(),
            policy_tags: Default::default(),
        },
        subject: subject(),
        predicate,
        object: EncodedValue::node(subject()),
        valid: ValidInterval::new(TimestampNs(start), end.map(TimestampNs)).unwrap(),
        confidence: Confidence::from_bits(0x3c00).unwrap(),
        props_ref: None,
    };
    [
        FieldChange {
            fact: fact.clone(),
            model_id,
            format: FieldFormat::Text,
            value: Some(FieldValue::Text(
                format!("passage revision{revision}").into(),
            )),
        },
        FieldChange {
            fact,
            model_id,
            format: FieldFormat::Dense {
                dim: 2,
                bit_width: 2,
                metric: VectorMetric::SquaredL2,
            },
            value: Some(FieldValue::Dense([revision as f32, 0.].into())),
        },
    ]
}

async fn write(
    db: &LocalStorage,
    branch: &BranchName,
    changes: Vec<FieldChange>,
    first: bool,
) -> Result<CommitEpoch> {
    db.apply_multimodal(
        WriteBatch::default(),
        MediaBatch {
            nodes: if first {
                vec![(subject(), true)]
            } else {
                vec![]
            },
            fields: changes,
        },
        WriteOptions {
            branch: branch.clone(),
            expected_head: None,
        },
    )
    .await
}

async fn snapshot(
    db: &LocalStorage,
    branch: &BranchName,
    commit: CommitEpoch,
    at: Option<i64>,
) -> SnapshotSearch {
    let ctx = AuthContext {
        snapshot: SnapshotView {
            branch: branch.clone(),
            commit,
            valid_at: at.map(TimestampNs),
        },
        principal: "reader".into(),
        namespace: "docs".into(),
        policy_tags: Default::default(),
    };
    SnapshotSearch::open(
        db,
        db,
        &AllFields,
        &ctx,
        GraphBudget {
            max_segments: 8,
            max_nodes: 32,
            max_edges: 128,
        },
    )
    .await
    .unwrap()
}

fn assert_revisions(
    index: &SnapshotSearch,
    pred: PredId,
    model: u32,
    expected: &[(u32, i64, Option<i64>)],
) {
    let text = index.text(pred, model, "passage", 16).unwrap();
    let vectors = index
        .vectors(pred, model, &[0., 0.], 16, SearchBudget::default())
        .unwrap();
    let mut wanted = expected.to_vec();
    if let Some(t) = index.snapshot.valid_at {
        for (_, start, end) in &mut wanted {
            *start = t.0;
            *end = t.0.checked_add(1);
        }
    }
    wanted.sort_unstable();
    for (is_text, hits) in [(true, text), (false, vectors)] {
        let mut result = Vec::new();
        for hit in hits {
            let fact = hit.fact;
            let revision = u32::try_from(fact.handle.id.sequence()).unwrap();
            assert_eq!(hit.model_id, model);
            assert_eq!(fact.predicate, pred);
            assert_eq!(fact.handle.tenant, index.snapshot.branch.tenant);
            assert_eq!(fact.subject, subject());
            assert_eq!(fact.handle.trust, TrustTier::ExternalUntrusted);
            if is_text {
                let term = format!("revision{revision}");
                assert!(
                    index
                        .text(pred, model, &term, 16)
                        .unwrap()
                        .iter()
                        .any(|h| h.fact.handle.id == fact.handle.id)
                );
            } else {
                assert_eq!(hit.score, f64::from(revision).powi(2));
            }
            result.push((
                revision,
                fact.valid.start().0,
                fact.valid.end().map(|t| t.0),
            ));
        }
        result.sort_unstable();
        assert_eq!(
            result, wanted,
            "text={is_text} snapshot={:?}",
            index.snapshot
        );
    }
}

async fn intervals(db: &LocalStorage, branch: &BranchName, epoch: CommitEpoch) {
    let closed = (2, -5, Some(7));
    let reopened = (3, 11, None);
    for (at, expected) in [
        (Some(i64::MIN), vec![]),
        (Some(-6), vec![]),
        (Some(-5), vec![closed]),
        (Some(6), vec![closed]),
        (Some(7), vec![]),
        (Some(10), vec![]),
        (Some(11), vec![reopened]),
        (Some(i64::MAX), vec![reopened]),
        (None, vec![closed, reopened]),
    ] {
        let search = snapshot(db, branch, epoch, at).await;
        assert_revisions(&search, PRED, MODEL, &expected);
        assert!(
            search
                .text(PRED, MODEL, "revision1", 16)
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn shortening_a_live_field_preserves_half_open_intervals_and_transaction_history() {
    let dir = TestDir::new();
    block_on(async {
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let main = db.ensure_main(TenantId(1)).unwrap();
        let original = write(
            &db,
            &main,
            fields(&main, PRED, MODEL, 1, -5, None).to_vec(),
            true,
        )
        .await
        .unwrap();
        let sealed = db
            .compact(&main, CompactionOptions::default())
            .await
            .unwrap()
            .snapshot
            .commit;
        let closed = write(
            &db,
            &main,
            fields(&main, PRED, MODEL, 2, -5, Some(7)).to_vec(),
            false,
        )
        .await
        .unwrap();
        assert_revisions(
            &snapshot(&db, &main, closed, Some(7)).await,
            PRED,
            MODEL,
            &[],
        );
        let hot = write(
            &db,
            &main,
            fields(&main, PRED, MODEL, 3, 11, None).to_vec(),
            false,
        )
        .await
        .unwrap();
        intervals(&db, &main, hot).await;
        let compacted = db
            .compact(&main, CompactionOptions::default())
            .await
            .unwrap()
            .snapshot
            .commit;
        drop(db);
        let db = LocalStorage::open(&dir.path, []).unwrap();
        intervals(&db, &main, compacted).await;
        for old in [original, sealed] {
            assert_revisions(
                &snapshot(&db, &main, old, Some(7)).await,
                PRED,
                MODEL,
                &[(1, -5, None)],
            );
        }
    });
}

#[test]
fn media_history_splits_hot_and_sealed_hits_at_permission_boundaries() {
    struct Windows;
    #[async_trait]
    impl SecurityEvaluator for Windows {
        async fn historical_grants(
            &self,
            ctx: &AuthContext,
            rows: &[FactHandle],
        ) -> Result<HistoryGrants> {
            assert!(ctx.snapshot.valid_at.is_none());
            Ok(HistoryGrants::new(vec![
                vec![
                    ValidInterval::new(TimestampNs(-5), Some(TimestampNs(2)))?,
                    ValidInterval::new(TimestampNs(4), Some(TimestampNs(8)))?,
                ];
                rows.len()
            ]))
        }
        async fn filter_facts(&self, _: &AuthContext, _: &[FactHandle]) -> Result<RoaringBitmap> {
            panic!("history must use certified intervals")
        }
        async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
            Ok((0..8).collect())
        }
    }
    let dir = TestDir::new();
    block_on(async {
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let main = db.ensure_main(TenantId(1)).unwrap();
        let hot = write(
            &db,
            &main,
            fields(&main, PRED, MODEL, 1, 0, Some(6)).to_vec(),
            true,
        )
        .await
        .unwrap();
        let sealed = db
            .compact(&main, CompactionOptions::default())
            .await
            .unwrap()
            .snapshot
            .commit;
        for commit in [hot, sealed] {
            let ctx = AuthContext {
                snapshot: SnapshotView {
                    branch: main.clone(),
                    commit,
                    valid_at: None,
                },
                principal: "reader".into(),
                namespace: "docs".into(),
                policy_tags: Default::default(),
            };
            let view = SnapshotSearch::open(
                &db,
                &db,
                &Windows,
                &ctx,
                GraphBudget {
                    max_nodes: 32,
                    max_edges: 128,
                    max_segments: 8,
                },
            )
            .await
            .unwrap();
            assert_revisions(&view, PRED, MODEL, &[(1, 0, Some(2)), (1, 4, Some(6))]);
        }
    });
}

#[test]
fn field_search_isolates_model_predicate_tenant_and_fork_with_shared_node_ids() {
    let dir = TestDir::new();
    block_on(async {
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let main = db.ensure_main(TenantId(1)).unwrap();
        let other = db.ensure_main(TenantId(2)).unwrap();
        let other_pred = PredId::new(41);
        let selections = [
            (PRED, MODEL, 1),
            (PRED, MODEL + 1, 2),
            (other_pred, MODEL, 3),
        ];
        let baseline = selections
            .into_iter()
            .flat_map(|(p, m, r)| fields(&main, p, m, r, 0, None))
            .collect();
        write(&db, &main, baseline, true).await.unwrap();
        db.compact(&main, CompactionOptions::default())
            .await
            .unwrap();
        let fork = BranchName {
            tenant: main.tenant,
            name: "draft".into(),
        };
        db.create_branch(&main, &fork).await.unwrap();
        let draft = write(
            &db,
            &fork,
            fields(&fork, PRED, MODEL, 4, 0, None).to_vec(),
            false,
        )
        .await
        .unwrap();
        let main_head = db.read_manifest(&main, None).await.unwrap().commit;
        write(
            &db,
            &other,
            fields(&other, PRED, MODEL, 5, 0, None).to_vec(),
            true,
        )
        .await
        .unwrap();
        let other_head = db
            .compact(&other, CompactionOptions::default())
            .await
            .unwrap()
            .snapshot
            .commit;
        for (branch, commit, revision) in [
            (&main, main_head, 1),
            (&fork, draft, 4),
            (&other, other_head, 5),
        ] {
            let s = snapshot(&db, branch, commit, None).await;
            assert_revisions(&s, PRED, MODEL, &[(revision, 0, None)]);
            for (p, m, r) in selections.into_iter().skip(1) {
                let expected = if branch == &other {
                    vec![]
                } else {
                    vec![(r, 0, None)]
                };
                assert_revisions(&s, p, m, &expected);
            }
            assert_revisions(&s, other_pred, MODEL + 1, &[]);
        }
    });
}

#[test]
fn incompatible_vector_format_rejects_the_entire_write_after_fork_and_restart() {
    let dir = TestDir::new();
    block_on(async {
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let main = db.ensure_main(TenantId(1)).unwrap();
        write(
            &db,
            &main,
            fields(&main, PRED, MODEL, 1, 0, None).to_vec(),
            true,
        )
        .await
        .unwrap();
        db.compact(&main, CompactionOptions::default())
            .await
            .unwrap();
        let draft = BranchName {
            tenant: main.tenant,
            name: "draft".into(),
        };
        db.create_branch(&main, &draft).await.unwrap();
        drop(db);
        let db = LocalStorage::open(&dir.path, []).unwrap();
        for branch in [&main, &draft] {
            let head = db.read_manifest(branch, None).await.unwrap().commit;
            for (dim, bit_width) in [(3, 2), (2, 3)] {
                let [text, mut vector] = fields(branch, PRED, MODEL, 99, 0, None);
                vector.format = FieldFormat::Dense {
                    dim,
                    bit_width,
                    metric: VectorMetric::SquaredL2,
                };
                vector.value = Some(FieldValue::Dense(vec![1.; dim as usize].into()));
                assert!(matches!(
                    write(&db, branch, vec![text, vector], false).await,
                    Err(Error::InvalidInput {
                        field: "vector model",
                        ..
                    })
                ));
                assert_eq!(db.read_manifest(branch, None).await.unwrap().commit, head);
                let s = snapshot(&db, branch, head, None).await;
                assert_revisions(&s, PRED, MODEL, &[(1, 0, None)]);
                assert!(s.text(PRED, MODEL, "revision99", 16).unwrap().is_empty());
            }
        }
    });
}
