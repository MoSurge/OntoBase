//! Exercise branch visibility through the same plugin boundary used by a client.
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
impl SecurityEvaluator for Policy {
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
    for (p, name) in [(2, "declared"), (3, "reported"), (4, "eligible")] {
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
