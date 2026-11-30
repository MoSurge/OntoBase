use super::*;

fn n(i: u64) -> NodeId {
    NodeId::Entity(EntityId::new(0, i).unwrap())
}
fn edge(p: u32, s: u64, o: u64, id: u64, start: i64, end: Option<i64>) -> FactChange {
    let mut change = change(p, id, "public", TrustTier::UserDirect);
    change.fact.subject = n(s);
    change.fact.object = EncodedValue::node(n(o));
    change.fact.valid = ValidInterval::new(TimestampNs(start), end.map(TimestampNs)).unwrap();
    change
}
async fn week12_schema(store: &LocalStorage, branch: &BranchName) {
    let mut model = OntologyDefinition::new(1, 1);
    for (p, name) in [
        (2, "owns"),
        (3, "independent"),
        (4, "eligible"),
        (5, "sameAs"),
    ] {
        model.tbox.predicates.insert(
            p,
            Property {
                name: name.into(),
                datatype: Datatype::Node,
                domain: None,
                range: None,
            },
        );
    }
    model.rbox.functional.insert(2);
    model.rbox.same_as = Some(5);
    store.register_ontology(TENANT, &model).unwrap();
    let mut next = store.read_manifest(branch, None).await.unwrap();
    let expected_head = next.commit;
    next.commit = CommitEpoch(expected_head.0 + 1);
    next.schema = SchemaEpoch(1);
    store
        .commit_manifest(ManifestDelta {
            expected_head,
            next,
        })
        .await
        .unwrap();
}
fn instant(branch: &BranchName, e: CommitEpoch, t: i64) -> AuthContext {
    let mut ctx = context(branch, e, "public");
    ctx.snapshot.valid_at = Some(TimestampNs(t));
    ctx
}

#[test]
fn week12_conflict_alias_overlay_and_recovery_share_one_source_epoch() {
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let branch = store.ensure_main(TENANT).unwrap();
        week12_schema(&store, &branch).await;
        let session = open(&store, &branch, Default::default()).await.unwrap();
        let conflicting = edge(2, 1, 3, 22, 10, Some(20));
        let eq = edge(5, 2, 3, 24, 14, Some(16));
        let epoch = write(
            &store,
            &branch,
            vec![
                edge(2, 1, 2, 21, 0, None),
                conflicting.clone(),
                eq.clone(),
                edge(3, 3, 8, 23, 0, None),
            ],
        )
        .await;
        session.submit_committed(&branch, epoch).await.unwrap();
        let hidden = context(&branch, epoch, "secret");
        assert!(
            session
                .conflicts(
                    &AuthContext {
                        snapshot: instant(&branch, epoch, 10).snapshot,
                        ..hidden
                    },
                    &Policy
                )
                .await
                .unwrap()
                .is_empty()
        );
        for (t, conflict) in [
            (9, false),
            (10, true),
            (13, true),
            (14, false),
            (15, false),
            (16, true),
            (19, true),
            (20, false),
        ] {
            let ctx = instant(&branch, epoch, t);
            assert_eq!(
                !session.conflicts(&ctx, &Policy).await.unwrap().is_empty(),
                conflict,
                "at {t}"
            );
            assert_eq!(
                session
                    .explain_reasoning(&ctx, target(), Default::default(), &Policy)
                    .await
                    .unwrap()
                    .is_some(),
                !conflict,
                "proof at {t}"
            );
            let members = session.alias_facts(&ctx, n(2), &Policy).await.unwrap();
            assert_eq!(
                members
                    .iter()
                    .any(|r| r.fact.handle.id == FactId::new(TENANT.0, 23).unwrap()),
                (14..16).contains(&t)
            );
        }
        let record_query = L1Query {
            subject: Some(n(1)),
            predicate: PredId::new(2),
            object: Some(EncodedValue::node(n(2))),
        };
        let mut history = instant(&branch, epoch, 0);
        history.snapshot.valid_at = None;
        let governed = session
            .query_l1(&history, record_query, Default::default(), &Policy)
            .await
            .unwrap();
        let intervals: Vec<_> = governed
            .iter()
            .map(|m| (m.valid.start().0, m.valid.end().map(|t| t.0)))
            .collect();
        assert_eq!(intervals, [(0, Some(10)), (14, Some(16)), (20, None)]);
        assert!(
            governed
                .iter()
                .all(|m| m.witness.source.fact.valid.start() == TimestampNs(0)
                    && m.witness.source.fact.valid.end().is_none())
        );
        let ctx = instant(&branch, epoch, 12);
        let checkpoint = store.entailed_checkpoint(&branch, None).await.unwrap();
        let mut hypothetical = eq.clone();
        hypothetical.fact.valid =
            ValidInterval::new(TimestampNs(12), Some(TimestampNs(14))).unwrap();
        let goal = L1Query {
            subject: Some(target().subject),
            predicate: target().predicate,
            object: Some(target().object),
        };
        let outcome = session
            .what_if(
                &ctx,
                SandboxRequest {
                    goal,
                    delta: OverlayDelta {
                        changes: vec![hypothetical],
                    },
                    budget: Default::default(),
                },
                &Policy,
            )
            .await
            .unwrap();
        assert!(outcome.added.contains(&target()));
        assert!(!outcome.conflicts_removed.is_empty());
        assert!(outcome.conflicts_added.is_empty());
        assert_eq!(
            store.entailed_checkpoint(&branch, None).await.unwrap(),
            checkpoint
        );
        assert_eq!(
            store.read_manifest(&branch, None).await.unwrap().commit,
            epoch
        );
        assert_eq!(session.conflicts(&ctx, &Policy).await.unwrap().len(), 1);
        let mut shrink = conflicting;
        shrink.fact.valid = ValidInterval::new(TimestampNs(10), Some(TimestampNs(12))).unwrap();
        let new_epoch = write(&store, &branch, vec![shrink]).await;
        session.submit_committed(&branch, new_epoch).await.unwrap();
        drop(session);
        drop(store);
        let reopened = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let session = open(&reopened, &branch, Default::default()).await.unwrap();
        assert!(
            session
                .conflicts(&instant(&branch, new_epoch, 12), &Policy)
                .await
                .unwrap()
                .is_empty()
        );
        let restored = session
            .explain_reasoning(
                &instant(&branch, new_epoch, 12),
                target(),
                Default::default(),
                &Policy,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.result.proofs.len(), 1);
        assert_eq!(
            restored.result.proofs[0].leaves,
            [FactId::new(TENANT.0, 21).unwrap()]
        );
        assert_eq!(session.conflicts(&ctx, &Policy).await.unwrap().len(), 1);
        assert!(
            session
                .explain_reasoning(&ctx, target(), Default::default(), &Policy)
                .await
                .unwrap()
                .is_none()
        );
    });
}

/// A pending remote evaluator owns a request resource until its future is dropped.
#[derive(Default)]
struct PendingPolicy(std::sync::atomic::AtomicUsize);
#[async_trait]
impl SecurityEvaluator for PendingPolicy {
    async fn filter_facts(&self, _: &AuthContext, _: &[FactHandle]) -> Result<RoaringBitmap> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Active<'a>(&'a AtomicUsize);
        impl Drop for Active<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.0.fetch_add(1, Ordering::SeqCst);
        let _guard = Active(&self.0);
        std::future::pending().await
    }
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        panic!("sandbox must use fact provenance")
    }
}

#[test]
fn week12_public_entry_times_out_pending_security_and_drops_cancelled_requests() {
    use std::{
        sync::atomic::Ordering,
        task::{Context, Poll},
    };
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let branch = store.ensure_main(TENANT).unwrap();
        week12_schema(&store, &branch).await;
        let session = open(&store, &branch, Default::default()).await.unwrap();
        let epoch = store.read_manifest(&branch, None).await.unwrap().commit;
        let ctx = instant(&branch, epoch, 0);
        let policy = PendingPolicy::default();
        let request = SandboxRequest {
            goal: L1Query {
                subject: Some(target().subject),
                predicate: target().predicate,
                object: Some(target().object),
            },
            delta: OverlayDelta {
                changes: vec![edge(2, 1, 2, 88, 0, None)],
            },
            budget: Budget {
                timeout: Duration::from_millis(100),
                ..Default::default()
            },
        };
        assert!(matches!(
            session.what_if(&ctx, request.clone(), &policy).await,
            Err(Error::Timeout { .. })
        ));
        assert_eq!(policy.0.load(Ordering::SeqCst), 0);
        // Drive the public future until the evaluator has taken ownership of its request.
        let mut fut = session.what_if(&ctx, request, &policy);
        let waker = futures_util::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        while policy.0.load(Ordering::SeqCst) == 0 {
            assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
        }
        drop(fut);
        assert_eq!(policy.0.load(Ordering::SeqCst), 0);
        assert!(
            store
                .entailed_checkpoint(&branch, None)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store.read_manifest(&branch, None).await.unwrap().commit,
            epoch
        );
    });
}

#[test]
fn week12_namespace_policy_is_bound_to_the_checkpoint_on_reopen() {
    use ontobase_reasoner::{SessionOptions, SessionRules};
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let branch = store.ensure_main(TENANT).unwrap();
        week12_schema(&store, &branch).await;
        let open_policy = || {
            ReasoningSession::open_configured(
                store.clone(),
                store.clone(),
                branch.clone(),
                None,
                SessionOptions {
                    rules: SessionRules {
                        rules: rules(),
                        ..Default::default()
                    },
                    conflict_policies: [(
                        Arc::from("public"),
                        ConflictPolicy::PreferHigherConfidence,
                    )]
                    .into(),
                },
                Default::default(),
                Default::default(),
            )
        };
        let session = open_policy().await.unwrap();
        let strong = edge(2, 1, 2, 61, 0, None);
        let mut weak = edge(2, 1, 3, 62, 0, None);
        weak.fact.confidence = Confidence::from_bits(0x3800).unwrap();
        let epoch = write(&store, &branch, vec![strong.clone(), weak.clone()]).await;
        session.submit_committed(&branch, epoch).await.unwrap();
        let ctx = instant(&branch, epoch, 2);
        let before = session.conflicts(&ctx, &Policy).await.unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].policy, ConflictPolicy::PreferHigherConfidence);
        assert_eq!(before[0].quarantined, [false, true]);
        assert!(
            session
                .explain_reasoning(&ctx, target(), Default::default(), &Policy)
                .await
                .unwrap()
                .is_some()
        );
        weak.fact.confidence = strong.fact.confidence;
        let tie = write(&store, &branch, vec![weak]).await;
        session.submit_committed(&branch, tie).await.unwrap();
        drop(session);
        assert!(matches!(
            open(&store, &branch, Default::default()).await,
            Err(Error::InvalidInput { .. })
        ));
        let session = open_policy().await.unwrap();
        assert_eq!(session.conflicts(&ctx, &Policy).await.unwrap(), before);
        let tied = session
            .conflicts(&instant(&branch, tie, 2), &Policy)
            .await
            .unwrap();
        assert_eq!(tied[0].quarantined, [true, true]);
    });
}
