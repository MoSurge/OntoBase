//! Exercise branch visibility through the same plugin boundary used by a client.
#[path = "session_security/checkpoint_v1.rs"]
mod checkpoint_v1;
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_reasoner::{
    ReasoningSession,
    engine::Budget,
    program::{Atom, Rule, Term, Triple},
};
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;
use std::{sync::Arc, time::Duration};

struct Policy;

#[async_trait]
impl ActionRuntime for Policy {
    async fn invoke(&self, _: ActionInvocation, _: &AuthContext) -> Result<ActionOutcome> {
        panic!("EXPLAIN must not invoke an action")
    }
}
#[async_trait]
impl FederationProvider for Policy {
    async fn resolve_table_provider(&self, _: &VirtualMappingId) -> Result<TableHandle> {
        panic!("local rule explanation must not invoke federation")
    }
}

#[async_trait]
impl SecurityEvaluator for Policy {
    async fn historical_grants(
        &self,
        ctx: &AuthContext,
        rows: &[FactHandle],
    ) -> Result<HistoryGrants> {
        HistoryGrants::time_invariant(&self.filter_facts(ctx, rows).await?, rows.len())
    }
    async fn filter_facts(&self, ctx: &AuthContext, rows: &[FactHandle]) -> Result<RoaringBitmap> {
        Ok(rows
            .iter()
            .enumerate()
            .filter(|(_, h)| {
                h.tenant == ctx.snapshot.branch.tenant
                    && h.namespace == ctx.namespace
                    && h.policy_tags.is_subset(&ctx.policy_tags)
            })
            .map(|(i, _)| i as u32)
            .collect())
    }
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Ok(RoaringBitmap::new())
    }
}

const TENANT: TenantId = TenantId(21);

async fn schema(store: &LocalStorage, branch: &BranchName, version: u64) {
    let mut model = OntologyDefinition::new(version, 1);
    for (p, name) in [
        (2, "declared"),
        (3, "reported"),
        (4, "eligible"),
        (5, "corroborated"),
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
    store.register_ontology(TENANT, &model).unwrap();
    let mut next = store.read_manifest(branch, None).await.unwrap();
    let expected_head = next.commit;
    next.commit = CommitEpoch(next.commit.0 + 1);
    next.schema = SchemaEpoch(version);
    store
        .commit_manifest(ManifestDelta {
            expected_head,
            next,
        })
        .await
        .unwrap();
}

#[test]
fn public_scores_lineage_and_threshold_are_isolated_across_history_and_restart() {
    use ontobase_reasoner::semiring::Dyadic;
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let branch = store.ensure_main(TENANT).unwrap();
        schema(&store, &branch, 1).await;
        let session = open(&store, &branch, Default::default()).await.unwrap();
        let mut public = change(2, 1, "public", TrustTier::ExternalUntrusted);
        public.fact.confidence = Confidence::from_bits(0x38cd).unwrap(); // nearest binary16 to 0.6
        let mut secret = change(3, 2, "secret", TrustTier::SystemVerified);
        secret.fact.confidence = Confidence::from_bits(0x3b33).unwrap(); // nearest binary16 to 0.9
        let both = write(&store, &branch, vec![public.clone(), secret.clone()]).await;
        session.submit_committed(&branch, both).await.unwrap();
        let options = ExplainOptions {
            exact_probability: true,
            ..Default::default()
        };
        let check = |report: SnapshotExplanation, score: Confidence| {
            assert_eq!(
                report.result.scores.viterbi,
                Dyadic::from_confidence(score).to_exact()
            );
            assert_eq!(
                report.result.probability.unwrap(),
                WeightedProbability {
                    value: Dyadic::from_confidence(score).to_exact(),
                    scope: ProbabilityScope::AllAuthorized
                }
            );
            assert!(report.result.complete);
            assert_eq!(report.result.proofs.len(), 1);
            let proof = &report.result.proofs[0];
            assert_eq!(proof.leaves, [public.fact.handle.id]);
            assert_eq!(proof.trust, TrustTier::ExternalUntrusted);
            assert_eq!(&*proof.tree.rule, "eligible-via-2");
            assert!(
                matches!(&proof.tree.premises[..],[Evidence::Stated(f)] if f.handle==public.fact.handle && f.confidence==score)
            );
            assert_eq!(report.result.monomial_counts.len(), 1);
            assert_eq!(report.result.monomials.len(), 1);
            assert!(report.result.monomials[0].contains(&PolicyAtom::Namespace("public".into())));
        };
        let ctx = context(&branch, both, "public");
        let report = session
            .explain_reasoning(&ctx, target(), options, &Policy)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(report.snapshot, ctx.snapshot);
        check(report, public.fact.confidence);
        let floor = ExplainOptions {
            min_confidence: Some(Confidence::from_bits(0x3a00).unwrap()),
            ..options
        };
        assert!(
            session
                .explain_reasoning(&ctx, target(), floor, &Policy)
                .await
                .unwrap()
                .is_none()
        );
        let private_report = session
            .explain_reasoning(
                &context(&branch, both, "secret"),
                target(),
                options,
                &Policy,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            private_report.result.scores.viterbi,
            Dyadic::from_confidence(secret.fact.confidence).to_exact()
        );

        let mut replacement = public.clone();
        replacement.fact.confidence = Confidence::from_bits(0x3400).unwrap();
        let lower = write(&store, &branch, vec![replacement.clone()]).await;
        let newer = context(&branch, lower, "public");
        assert!(matches!(
            session
                .explain_reasoning(&newer, target(), options, &Policy)
                .await,
            Err(Error::NotEntailed { .. })
        ));
        session.submit_committed(&branch, lower).await.unwrap();
        drop(session);
        drop(store);
        let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let recovered = open(&store, &branch, Default::default()).await.unwrap();
        check(
            recovered
                .explain_reasoning(&newer, target(), options, &Policy)
                .await
                .unwrap()
                .unwrap(),
            replacement.fact.confidence,
        );
        check(
            recovered
                .explain_reasoning(&ctx, target(), options, &Policy)
                .await
                .unwrap()
                .unwrap(),
            public.fact.confidence,
        );
    });
}

#[test]
fn authorized_explain_weights_a_shared_stated_event_once_and_distinguishes_truncation() {
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let branch = store.ensure_main(TENANT).unwrap();
        schema(&store, &branch, 1).await;
        let mut scored_rules = rules();
        for (r, p) in scored_rules.iter_mut().zip([3, 5]) {
            let mut atom = r.head;
            atom.predicate = PredId::new(2);
            let mut other = atom;
            other.predicate = PredId::new(p);
            r.body = vec![atom, other];
        }
        let session = ReasoningSession::open(
            store.clone(),
            store.clone(),
            branch.clone(),
            None,
            scored_rules,
            Default::default(),
            Default::default(),
        )
        .await
        .unwrap();
        let mut inputs = Vec::new();
        for p in [2, 3, 5] {
            let mut c = change(p, u64::from(p), "public", TrustTier::UserDirect);
            c.fact.confidence = Confidence::from_bits(0x3800).unwrap(); // 1/2
            inputs.push(c);
        }
        let e = write(&store, &branch, inputs).await;
        session.submit_committed(&branch, e).await.unwrap();
        for (k, n, bits, scope) in [
            (8, 3, 3, ProbabilityScope::AllAuthorized),
            (1, 1, 2, ProbabilityScope::SelectedProofs),
        ] {
            let options = ExplainOptions {
                top_k: k,
                exact_probability: true,
                ..Default::default()
            };
            let result = session
                .explain_reasoning(&context(&branch, e, "public"), target(), options, &Policy)
                .await
                .unwrap()
                .unwrap()
                .result;
            assert_eq!(result.complete, k == 8);
            assert_eq!(result.proofs.len(), k.min(2));
            assert_eq!(
                result.monomial_counts.values().copied().collect::<Vec<_>>(),
                [2]
            );
            assert_eq!(
                result.probability,
                Some(WeightedProbability {
                    value: ExactDyadic {
                        numerator_le: vec![n],
                        fractional_bits: bits
                    },
                    scope
                })
            );
        }
    });
}

#[test]
fn runtime_uses_injected_security_and_scored_program_survives_restart() {
    use ontobase_reasoner::SessionRules;
    use ontobase_runtime::OntoBaseBuilder;
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let branch = store.ensure_main(TENANT).unwrap();
        schema(&store, &branch, 1).await;
        let weight = RuleWeight {
            confidence: Confidence::from_bits(0x3800).unwrap(),
            cost: 7,
        };
        let config = || SessionRules {
            rules: rules(),
            weights: [("eligible-via-2".into(), weight)].into(),
        };
        let session = ReasoningSession::open_scored(
            store.clone(),
            store.clone(),
            branch.clone(),
            None,
            config(),
            Default::default(),
            Default::default(),
        )
        .await
        .unwrap();
        let runtime = OntoBaseBuilder {
            storage: store.clone(),
            catalog: store.clone(),
            reasoner: Arc::new(session),
            security: Arc::new(Policy),
            action_runtime: Arc::new(Policy),
            federation: Arc::new(Policy),
        }
        .build();
        let mut public = change(2, 1, "public", TrustTier::UserDirect);
        public.fact.confidence = Confidence::from_bits(0x3800).unwrap();
        let receipt = runtime
            .apply_and_entail(
                WriteBatch {
                    changes: vec![public, change(3, 2, "secret", TrustTier::SystemVerified)],
                    ..Default::default()
                },
                WriteOptions {
                    branch: branch.clone(),
                    expected_head: None,
                },
            )
            .await
            .unwrap();
        receipt.entailment.unwrap();
        let ctx = context(&branch, receipt.source, "public");
        let options = ExplainOptions {
            order: ScoreOrder::Tropical,
            exact_probability: true,
            ..Default::default()
        };
        let result = runtime
            .explain_reasoning(&ctx, target(), options)
            .await
            .unwrap()
            .unwrap()
            .result;
        let exact = |num, frac| ExactDyadic {
            numerator_le: vec![num],
            fractional_bits: frac,
        };
        assert_eq!(
            result.scores,
            ExactScores {
                viterbi: exact(1, 2),
                godel: exact(1, 1),
                tropical: exact(15, 1)
            }
        );
        assert_eq!(result.probability.unwrap().value, exact(1, 1));
        assert_eq!(result.proofs[0].tree.weight, weight);
        drop(runtime);
        drop(store);
        let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        assert!(matches!(
            open(&store, &branch, Default::default()).await,
            Err(Error::InvalidInput {
                field: "reasoning program",
                ..
            })
        ));
        let recovered = ReasoningSession::open_scored(
            store.clone(),
            store.clone(),
            branch,
            None,
            config(),
            Default::default(),
            Default::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            recovered
                .explain_reasoning(&ctx, target(), options, &Policy)
                .await
                .unwrap()
                .unwrap()
                .result
                .scores,
            result.scores
        );
    });
}

#[test]
fn candidate_indices_stay_bound_to_physical_slots_when_two_handles_compare_equal() {
    struct FirstOnly;
    #[async_trait]
    impl SecurityEvaluator for FirstOnly {
        async fn filter_facts(
            &self,
            _: &AuthContext,
            rows: &[FactHandle],
        ) -> Result<RoaringBitmap> {
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0], rows[1]);
            Ok([0].into_iter().collect())
        }
        async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
            unreachable!()
        }
    }
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let branch = store.ensure_main(TENANT).unwrap();
        schema(&store, &branch, 1).await;
        let session = open(&store, &branch, Default::default()).await.unwrap();
        let mut low = change(2, 11, "public", TrustTier::UserDirect);
        low.fact.confidence = Confidence::from_bits(0x3400).unwrap();
        let high = change(3, 11, "public", TrustTier::UserDirect);
        let e = write(&store, &branch, vec![low, high]).await;
        session.submit_committed(&branch, e).await.unwrap();
        let result = session
            .explain_reasoning(
                &context(&branch, e, "public"),
                target(),
                ExplainOptions {
                    exact_probability: true,
                    ..Default::default()
                },
                &FirstOnly,
            )
            .await
            .unwrap()
            .unwrap()
            .result;
        assert_eq!(result.proofs.len(), 1);
        assert_eq!(&*result.proofs[0].tree.rule, "eligible-via-2");
        assert_eq!(
            result.scores.viterbi,
            ExactDyadic {
                numerator_le: vec![1],
                fractional_bits: 2
            }
        );
        assert_eq!(result.probability.unwrap().value, result.scores.viterbi);
    });
}

fn rules() -> Vec<Rule> {
    let atom = |p| Atom {
        subject: Term::Var(0),
        predicate: PredId::new(p),
        object: Term::Var(1),
    };
    [2, 3]
        .map(|p| Rule {
            id: format!("eligible-via-{p}"),
            body: vec![atom(p)],
            head: atom(4),
        })
        .into()
}
fn target() -> Triple {
    let node = |s| NodeId::Entity(EntityId::new(0, s).unwrap());
    Triple {
        subject: node(1),
        predicate: PredId::new(4),
        object: EncodedValue::node(node(2)),
    }
}
fn change(p: u32, id: u64, namespace: &str, trust: TrustTier) -> FactChange {
    let t = target();
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            subject: t.subject,
            predicate: PredId::new(p),
            object: t.object,
            valid: ValidInterval::new(TimestampNs(-2), None).unwrap(),
            handle: FactHandle {
                id: FactId::new(TENANT.0, id).unwrap(),
                tenant: TENANT,
                kind: FactKind::Stated,
                namespace: namespace.into(),
                trust,
                policy_tags: Arc::new([Arc::from("read")].into()),
            },
            confidence: Confidence::from_bits(0x3c00).unwrap(),
            props_ref: None,
        },
    }
}
fn context(branch: &BranchName, commit: CommitEpoch, namespace: &str) -> AuthContext {
    AuthContext {
        snapshot: SnapshotView {
            branch: branch.clone(),
            commit,
            valid_at: Some(TimestampNs(1)),
        },
        namespace: namespace.into(),
        principal: "reader".into(),
        policy_tags: [Arc::from("read")].into(),
    }
}
async fn open(
    store: &Arc<LocalStorage>,
    branch: &BranchName,
    budget: Budget,
) -> Result<ReasoningSession> {
    ReasoningSession::open(
        store.clone(),
        store.clone(),
        branch.clone(),
        None,
        rules(),
        Default::default(),
        budget,
    )
    .await
}
async fn write(store: &LocalStorage, branch: &BranchName, changes: Vec<FactChange>) -> CommitEpoch {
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

#[test]
fn permissions_follow_complete_alternative_proofs_at_the_pinned_commit_after_restart() {
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let branch = store.ensure_main(TENANT).unwrap();
        schema(&store, &branch, 1).await;
        let session = open(&store, &branch, Default::default()).await.unwrap();
        let private = change(2, 10, "private", TrustTier::SystemVerified);
        let mut public = change(3, 11, "public", TrustTier::ExternalUntrusted);
        let both = write(&store, &branch, vec![private.clone(), public.clone()]).await;
        let ctx = context(&branch, both, "public");
        assert!(matches!(
            session.wait_entailed(both, Duration::from_millis(2)).await,
            Err(Error::Timeout { .. })
        ));
        // A forged payload cannot add a third Stated premise to the journal.
        session
            .submit_delta(
                both,
                FactDeltaBatch {
                    changes: vec![change(3, 99, "forged", TrustTier::UserDirect)],
                },
            )
            .await
            .unwrap();
        let proof = session
            .authorized_proof(&ctx, target(), &Policy)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(proof.leaves, vec![public.fact.handle.clone()]);
        assert_eq!(proof.trust, TrustTier::ExternalUntrusted);
        assert_eq!(proof.rules, ["eligible-via-3"]);
        assert!(
            session
                .authorized_proof(&context(&branch, both, "forged"), target(), &Policy)
                .await
                .unwrap()
                .is_none()
        );
        let mut no_tags = ctx.clone();
        no_tags.policy_tags.clear();
        assert!(
            session
                .authorized_proof(&no_tags, target(), &Policy)
                .await
                .unwrap()
                .is_none()
        );
        let hidden = store.inferred_facts(ctx.snapshot.clone()).await.unwrap();
        assert_eq!(hidden.len(), 1);
        public.kind = ChangeKind::Retract;
        let latest = write(&store, &branch, vec![public]).await;
        assert!(matches!(
            store
                .inferred_facts(context(&branch, latest, "public").snapshot)
                .await,
            Err(Error::NotEntailed { .. })
        ));
        session.submit_committed(&branch, latest).await.unwrap();
        assert_eq!(
            store
                .inferred_facts(context(&branch, latest, "public").snapshot)
                .await
                .unwrap()[0]
                .handle
                .id,
            hidden[0].handle.id
        );
        drop(session);
        drop(store);
        let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let session = open(&store, &branch, Default::default()).await.unwrap();
        assert!(
            session
                .authorized_proof(&context(&branch, latest, "public"), target(), &Policy)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            session
                .authorized_proof(&ctx, target(), &Policy)
                .await
                .unwrap()
                .unwrap()
                .leaves,
            proof.leaves
        );
        assert_eq!(
            session
                .authorized_proof(&context(&branch, latest, "private"), target(), &Policy)
                .await
                .unwrap()
                .unwrap()
                .leaves,
            [private.fact.handle]
        );
        let dag = session
            .explain_fact(hidden[0].handle.id, false)
            .await
            .unwrap();
        assert_eq!(
            dag.derivations[0].premises.as_ref(),
            [FactId::new(TENANT.0, 10).unwrap()]
        );
        assert!(matches!(
            session.explain_fact(dag.root, true).await,
            Err(Error::Unsupported { .. })
        ));
    });
}

#[test]
fn exhausted_rule_leaves_prior_watermark_and_schema_and_rule_mismatch_fail_closed() {
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let branch = store.ensure_main(TENANT).unwrap();
        schema(&store, &branch, 1).await;
        let base = store.read_manifest(&branch, None).await.unwrap().commit;
        let small = open(
            &store,
            &branch,
            Budget {
                max_derived: 0,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        small.submit_committed(&branch, base).await.unwrap();
        let e = write(
            &store,
            &branch,
            vec![change(2, 7, "public", TrustTier::UserDirect)],
        )
        .await;
        for _ in 0..2 {
            assert!(
                matches!(small.submit_committed(&branch,e).await,Err(Error::ReasoningBudget{epoch,rule:Some(rule),..}) if epoch==e && rule=="eligible-via-2")
            );
        }
        assert_eq!(
            store
                .entailed_checkpoint(&branch, None)
                .await
                .unwrap()
                .unwrap()
                .epoch,
            base
        );
        assert_eq!(store.read_manifest(&branch, None).await.unwrap().commit, e);
        assert!(
            store
                .inferred_facts(context(&branch, base, "public").snapshot)
                .await
                .unwrap()
                .is_empty()
        );
        let fresh = open(&store, &branch, Default::default()).await.unwrap();
        fresh.submit_committed(&branch, e).await.unwrap();
        small.submit_committed(&branch, e).await.unwrap();
        assert_eq!(small.wait_entailed(e, Duration::ZERO).await.unwrap(), e);
        assert!(matches!(
            ReasoningSession::open(
                store.clone(),
                store.clone(),
                branch.clone(),
                None,
                vec![],
                Default::default(),
                Default::default()
            )
            .await,
            Err(Error::InvalidInput {
                field: "reasoning program",
                ..
            })
        ));
        schema(&store, &branch, 2).await;
        let next = store.read_manifest(&branch, None).await.unwrap().commit;
        assert!(fresh.submit_committed(&branch, next).await.is_err());
        assert!(open(&store, &branch, Default::default()).await.is_err());
        assert_eq!(
            store
                .entailed_checkpoint(&branch, None)
                .await
                .unwrap()
                .unwrap()
                .epoch,
            e
        );
        assert_eq!(
            store
                .inferred_facts(context(&branch, e, "public").snapshot)
                .await
                .unwrap()
                .len(),
            1
        );
    });
}
#[path = "session_security/query_replay.rs"]
mod query_replay;
#[path = "session_security/week12.rs"]
mod week12;
