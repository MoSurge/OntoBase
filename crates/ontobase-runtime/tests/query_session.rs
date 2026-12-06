//! The same session executes immutable graph, hot delta, logical ontology and native federation reads.
use arrow::array::{BinaryArray, Int64Array, RecordBatch, UInt8Array};
use datafusion_execution::TaskContext;
use futures_util::TryStreamExt;
use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_query::{
    QueryRelation, QuerySession,
    federation::{FederatedBatch, FederationRegistry, RowEvidence, arrow_schema},
    planner::{Pattern, Slot, Template},
};
use ontobase_reasoner::{
    ReasoningSession,
    program::{Atom, Rule, Term},
};
use ontobase_runtime::OntoBaseBuilder;
use ontobase_segment::graph::GraphBudget;
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

const GRAPH: GraphBudget = GraphBudget {
    max_segments: 8,
    max_nodes: 50,
    max_edges: 50,
};
const TENANT: TenantId = TenantId(12);
const SOURCE: u32 = 2;
const PARENT: u32 = 3;
const DERIVED: u32 = 4;

#[path = "query_session/history.rs"]
mod history;
#[path = "query_session/rdf_mixed_history.rs"]
mod rdf_mixed_history;
#[path = "query_session/rdf_query_scope.rs"]
mod rdf_query_scope;
#[path = "query_session/retrieval.rs"]
mod retrieval;

fn node(n: u64) -> NodeId {
    NodeId::Entity(EntityId::new(TENANT.0, n).unwrap())
}

async fn install_schema(db: &LocalStorage, branch: &BranchName) {
    let mut model = OntologyDefinition::new(1, 1);
    for (p, name) in [
        (SOURCE, "direct"),
        (PARENT, "parent"),
        (DERIVED, "reachable"),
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
    model.rbox.subproperty.push((SOURCE, PARENT));
    db.register_ontology(TENANT, &model).unwrap();
    let mut next = db.read_manifest(branch, None).await.unwrap();
    let expected_head = next.commit;
    next.schema = SchemaEpoch(1);
    next.commit.0 += 1;
    db.commit_manifest(ManifestDelta {
        expected_head,
        next,
    })
    .await
    .unwrap();
}

fn edge(target: u64, secret: bool, start: i64) -> FactChange {
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(TENANT.0, target).unwrap(),
                tenant: TENANT,
                namespace: "graph".into(),
                kind: FactKind::Stated,
                trust: TrustTier::ExternalUntrusted,
                policy_tags: Arc::new(if secret {
                    ["staff".into()].into()
                } else {
                    PolicyTagSet::new()
                }),
            },
            subject: node(1),
            predicate: PredId::new(SOURCE),
            object: EncodedValue::node(node(target)),
            valid: ValidInterval::new(TimestampNs(start), Some(TimestampNs(20))).unwrap(),
            props_ref: None,
            confidence: Confidence::ONE,
        },
    }
}

async fn write(db: &LocalStorage, branch: &BranchName, changes: Vec<FactChange>) -> CommitEpoch {
    db.apply_batch(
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

struct Plugins {
    ordinals: HashMap<SegmentId, RoaringBitmap>,
    table: TableHandle,
    fact_checks: AtomicUsize,
    ordinal_checks: AtomicUsize,
    resolutions: AtomicUsize,
}

/// A catalog is allowed to return the latest manifest at or before the
/// requested epoch. Use this behavior for future epochs as well as history.
struct NearestManifest(Arc<LocalStorage>, AtomicUsize);

#[async_trait]
impl CatalogControlPlane for NearestManifest {
    async fn read_manifest(
        &self,
        branch: &BranchName,
        at: Option<CommitEpoch>,
    ) -> Result<SemanticSnapshot> {
        self.1.fetch_add(1, Ordering::Relaxed);
        let head = self.0.read_manifest(branch, None).await?;
        if at.is_some_and(|e| e < head.commit) {
            self.0.read_manifest(branch, at).await
        } else {
            Ok(head)
        }
    }
    fn current_tbox(&self, tenant: TenantId, branch: &BranchName) -> Result<Arc<ImmutableTBox>> {
        self.0.current_tbox(tenant, branch)
    }
    async fn commit_manifest(&self, _: ManifestDelta) -> Result<SemanticSnapshot> {
        panic!("read-only query attempted a catalog write")
    }
    async fn create_branch(&self, _: &BranchName, _: &BranchName) -> Result<BranchMeta> {
        panic!("read-only query attempted to create a branch")
    }
}
#[async_trait]
impl SecurityEvaluator for Plugins {
    async fn filter_facts(&self, ctx: &AuthContext, facts: &[FactHandle]) -> Result<RoaringBitmap> {
        self.fact_checks.fetch_add(1, Ordering::Relaxed);
        Ok(facts
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                f.kind == FactKind::Stated
                    && f.tenant == ctx.snapshot.branch.tenant
                    && f.namespace == ctx.namespace
                    && f.policy_tags.is_subset(&ctx.policy_tags)
            })
            .map(|(i, _)| i as u32)
            .collect())
    }
    async fn allowed_ordinals(&self, _: &AuthContext, id: SegmentId) -> Result<RoaringBitmap> {
        self.ordinal_checks.fetch_add(1, Ordering::Relaxed);
        self.ordinals
            .get(&id)
            .cloned()
            .ok_or(Error::PermissionDenied)
    }
}
#[async_trait]
impl FederationProvider for Plugins {
    async fn resolve_table_provider(&self, mapping: &VirtualMappingId) -> Result<TableHandle> {
        self.resolutions.fetch_add(1, Ordering::Relaxed);
        if &self.table.mapping == mapping {
            Ok(self.table.clone())
        } else {
            Err(Error::PermissionDenied)
        }
    }
}
#[async_trait]
impl ActionRuntime for Plugins {
    async fn invoke(&self, _: ActionInvocation, _: &AuthContext) -> Result<ActionOutcome> {
        panic!("a query must never dispatch an action")
    }
}

async fn targets(
    session: &QuerySession,
    p: u32,
    relation: QueryRelation,
    expected_kind: FactKind,
) -> Vec<u64> {
    let template = Template::new(vec![Pattern {
        subject: Slot::Param(0),
        predicate: PredId::new(p),
        object: Slot::Var(0),
    }])
    .unwrap();
    let plan = session.prepare(&template, &[4]).unwrap();
    let results: Vec<_> = session
        .execute(
            &plan,
            &[EncodedValue::node(node(1))],
            relation,
            Default::default(),
        )
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let mut out = vec![];
    for batch in results {
        let vars = batch["v0"].as_any().downcast_ref::<BinaryArray>().unwrap();
        let kind = batch["fact_kind_0"]
            .as_any()
            .downcast_ref::<UInt8Array>()
            .unwrap();
        let trust = batch["trust_tier"]
            .as_any()
            .downcast_ref::<UInt8Array>()
            .unwrap();
        for i in 0..batch.num_rows() {
            assert_eq!(kind.value(i), expected_kind as u8);
            assert_eq!(trust.value(i), TrustTier::ExternalUntrusted as u8);
            let NodeId::Entity(id) =
                NodeId::from_be_bytes(vars.value(i).try_into().unwrap()).unwrap()
            else {
                panic!("expected target entity")
            };
            out.push(id.sequence());
        }
    }
    out.sort_unstable();
    out
}

#[test]
fn request_pins_graph_federation_l1_and_authorized_l2_through_all_consistency_modes() {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let path = tempfile::tempdir().unwrap();
            let db = Arc::new(LocalStorage::open(path.path(), []).unwrap());
            let branch = db.ensure_main(TENANT).unwrap();
            install_schema(&db, &branch).await;
            let rule_atom = |p| Atom {
                subject: Term::Var(0),
                predicate: PredId::new(p),
                object: Term::Var(1),
            };
            let reasoner = Arc::new(
                ReasoningSession::open(
                    db.clone(),
                    db.clone(),
                    branch.clone(),
                    None,
                    vec![Rule {
                        id: "reachable-via-parent".into(),
                        head: rule_atom(DERIVED),
                        body: vec![rule_atom(PARENT)],
                    }],
                    Default::default(),
                    Default::default(),
                )
                .await
                .unwrap(),
            );
            let cut = write(&db, &branch, vec![edge(2, false, 0), edge(7, true, 0)]).await;
            reasoner.submit_committed(&branch, cut).await.unwrap();
            let sealed = db.compact(&branch, Default::default()).await.unwrap().snapshot;
            assert!(!sealed.segments.is_empty());
            reasoner
                .submit_committed(&branch, sealed.commit)
                .await
                .unwrap();
            let mut ordinals = HashMap::new();
            for &id in sealed.segments.iter() {
                let count = db.open_segment(id).await.unwrap().node_count;
                ordinals.insert(id, (0..count).collect());
            }
            let table = TableHandle {
                mapping: VirtualMappingId("source".into()),
                provider: "arrow".into(),
                resource: "snapshot".into(),
                columns: Arc::from([ColumnMeta {
                    name: "target".into(),
                    value_type: ValueType::Int64,
                    nullable: false,
                }]),
            };
            let plugins = Arc::new(Plugins {
                table: table.clone(),
                ordinals,
                fact_checks: 0.into(),
                ordinal_checks: 0.into(),
                resolutions: 0.into(),
            });
            let catalog = Arc::new(NearestManifest(db.clone(), 0.into()));
            let app = OntoBaseBuilder {
                storage: db.clone(),
                catalog: catalog.clone(),
                reasoner: reasoner.clone(),
                security: plugins.clone(),
                action_runtime: plugins.clone(),
                federation: plugins.clone(),
            }
            .build();
            let engine = app.query_engine(Default::default()).unwrap();
            let mut ctx = AuthContext {
                snapshot: SnapshotView {
                    branch: branch.clone(),
                    commit: sealed.commit,
                    valid_at: Some(TimestampNs(10)),
                },
                principal: "user".into(),
                namespace: "graph".into(),
                policy_tags: PolicyTagSet::new(),
            };
            let old = engine
                .open(
                    ctx.clone(),
                    EntailmentRead::ReadMyWrites,
                    GRAPH,
                    Default::default(),
                )
                .await
                .unwrap();
            check_grounding_witnesses(&old).await;
            assert_eq!(
                targets(&old, SOURCE, QueryRelation::Graph, FactKind::Stated).await,
                [2]
            );
            let mut federation = FederationRegistry::default();
            let evidence = [edge(7, true, 0), edge(2, false, 0)]
                .into_iter()
                .map(|c| RowEvidence {
                    fact: c.fact.handle,
                    valid: c.fact.valid,
                })
                .collect();
            let batch = RecordBatch::try_new(
                arrow_schema(&table).unwrap(),
                vec![Arc::new(Int64Array::from(vec![7, 2]))],
            )
            .unwrap();
            federation
                .register(
                    &sealed,
                    table.clone(),
                    vec![FederatedBatch { batch, evidence }],
                )
                .unwrap();
            let governed = old
                .resolve_table(&federation, &table.mapping)
                .await
                .unwrap();
            let visible: Vec<_> = governed
                .scan_plan(None, None)
                .unwrap()
                .execute(0, Arc::new(TaskContext::default()))
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            assert_eq!(
                visible[0]
                    .column(0)
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .unwrap()
                    .values()
                    .as_ref(),
                &[2]
            );
            assert_eq!(plugins.resolutions.load(Ordering::Relaxed), 1);

            let hot = write(&db, &branch, vec![edge(3, false, 5)]).await;
            ctx.snapshot.commit = hot;
            let prior = db
                .entailed_checkpoint(&branch, None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(prior.epoch, sealed.commit);
            let eventual = engine
                .open(
                    ctx.clone(),
                    EntailmentRead::EventualSnapshot,
                    GRAPH,
                    Default::default(),
                )
                .await
                .unwrap();
            assert_eq!(eventual.context().snapshot.commit, sealed.commit);
            assert_eq!(
                targets(&eventual, SOURCE, QueryRelation::Graph, FactKind::Stated).await,
                [2]
            );
            assert_eq!(
                targets(
                    &eventual,
                    DERIVED,
                    QueryRelation::Ontology,
                    FactKind::Inferred
                )
                .await,
                [2]
            );
            let insufficient = EntailmentRead::StrictInlineDelta {
                max_commits: 1,
                max_changes: 0,
            };
            assert!(
                engine
                    .open(ctx.clone(), insufficient, GRAPH, Default::default())
                    .await
                    .is_err()
            );
            let inline = EntailmentRead::StrictInlineDelta {
                max_commits: 1,
                max_changes: 1,
            };
            let draft = engine
                .open(ctx.clone(), inline, GRAPH, Default::default())
                .await
                .unwrap();
            assert_eq!(draft.context().snapshot, ctx.snapshot);
            assert_eq!(
                targets(&draft, SOURCE, QueryRelation::Graph, FactKind::Stated).await,
                [2, 3]
            );
            assert_eq!(
                targets(&draft, PARENT, QueryRelation::Ontology, FactKind::Stated).await,
                [2, 3]
            );
            assert_eq!(
                targets(&draft, DERIVED, QueryRelation::Ontology, FactKind::Inferred).await,
                [2, 3]
            );
            assert!(
                draft
                    .resolve_table(&federation, &table.mapping)
                    .await
                    .is_err()
            );
            assert_eq!(
                db.entailed_checkpoint(&branch, None)
                    .await
                    .unwrap()
                    .unwrap(),
                prior
            );
            assert_eq!(db.read_manifest(&branch, None).await.unwrap().commit, hot);
            let short = ReasoningBudget {
                timeout: Duration::from_millis(30),
                ..Default::default()
            };
            assert!(matches!(
                engine
                    .open(ctx.clone(), EntailmentRead::ReadMyWrites, GRAPH, short)
                    .await,
                Err(Error::Timeout { .. })
            ));
            reasoner.submit_committed(&branch, hot).await.unwrap();
            ctx.policy_tags.insert("staff".into());
            let privileged = engine
                .open(
                    ctx.clone(),
                    EntailmentRead::ReadMyWrites,
                    GRAPH,
                    Default::default(),
                )
                .await
                .unwrap();
            check_hidden_media_root(&privileged, &draft).await;
            assert_eq!(
                targets(
                    &privileged,
                    DERIVED,
                    QueryRelation::Ontology,
                    FactKind::Inferred
                )
                .await,
                [2, 3, 7]
            );
            assert_eq!(
                targets(&old, DERIVED, QueryRelation::Ontology, FactKind::Inferred).await,
                [2]
            );
            let mut future = ctx.clone();
            future.snapshot.commit = CommitEpoch(hot.0 + 100);
            for mode in [EntailmentRead::ReadMyWrites, inline] {
                assert!(matches!(
                    engine.open(future.clone(), mode, GRAPH, Default::default()).await,
                    Err(Error::NotEntailed { requested, available: Some(e) }) if requested == future.snapshot.commit && e == hot
                ));
            }
            let latest = engine.open(future, EntailmentRead::EventualSnapshot, GRAPH, Default::default()).await.unwrap();
            assert_eq!(latest.context().snapshot.commit, hot);
            assert!(catalog.1.load(Ordering::Relaxed) > 0);
            ctx.snapshot.valid_at = Some(TimestampNs(20));
            let expired = engine
                .open(ctx, EntailmentRead::ReadMyWrites, GRAPH, Default::default())
                .await
                .unwrap();
            assert!(
                targets(
                    &expired,
                    DERIVED,
                    QueryRelation::Ontology,
                    FactKind::Inferred
                )
                .await
                .is_empty()
            );
            assert!(
                targets(&expired, SOURCE, QueryRelation::Graph, FactKind::Stated)
                    .await
                    .is_empty()
            );
            assert!(plugins.fact_checks.load(Ordering::Relaxed) > 0);
            assert!(plugins.ordinal_checks.load(Ordering::Relaxed) > 0);
        });
}

/// Same-SPO substitution and a fresh work budget per candidate both let a
/// forged media witness bypass the pinned inference boundary.
async fn check_grounding_witnesses(session: &QuerySession) {
    use std::collections::BTreeSet;
    let facts = session
        .conclusions(
            &BTreeSet::from([PredId::new(DERIVED)]),
            false,
            Default::default(),
        )
        .await
        .unwrap();
    let fact = facts
        .iter()
        .find(|f| f.handle.kind == FactKind::Inferred)
        .unwrap();
    let goal = ReasoningTriple {
        subject: fact.subject,
        predicate: fact.predicate,
        object: fact.object,
    };
    let real = (fact.handle.id, goal);
    let fake = (FactId::new(TENANT.0, 91_001).unwrap(), goal);
    let other = (FactId::new(TENANT.0, 91_002).unwrap(), goal);
    let wrong_goal = (
        real.0,
        ReasoningTriple {
            predicate: PredId::new(SOURCE),
            ..goal
        },
    );
    let roots = session
        .media_proofs(&BTreeSet::from([real, fake, wrong_goal]), 65536)
        .await
        .unwrap();
    assert_eq!(roots.len(), 1);
    assert!(
        roots[&real]
            .iter()
            .any(|h| h.id == FactId::new(TENANT.0, 2).unwrap())
    );
    for absent in [fake, other] {
        assert!(
            session
                .media_proofs(&BTreeSet::from([absent]), 3)
                .await
                .unwrap()
                .is_empty()
        );
    }
    let error = session
        .media_proofs(&BTreeSet::from([fake, other]), 3)
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Backend { source, .. } if source.downcast_ref::<ontobase_query::join::JoinBudgetExceeded>().is_some_and(|e| e.resource == "physical visits" && e.limit == 3))
    );
}

async fn check_hidden_media_root(privileged: &QuerySession, public: &QuerySession) {
    use std::collections::BTreeSet;
    assert_eq!(privileged.context().snapshot, public.context().snapshot);
    let facts = privileged
        .conclusions(
            &BTreeSet::from([PredId::new(DERIVED)]),
            false,
            Default::default(),
        )
        .await
        .unwrap();
    let hidden = facts
        .iter()
        .find(|f| f.handle.kind == FactKind::Inferred && f.object == EncodedValue::node(node(7)))
        .unwrap();
    let key = (
        hidden.handle.id,
        ReasoningTriple {
            subject: hidden.subject,
            predicate: hidden.predicate,
            object: hidden.object,
        },
    );
    let input = BTreeSet::from([key]);
    assert_eq!(
        privileged.media_proofs(&input, 65536).await.unwrap()[&key][0].id,
        FactId::new(TENANT.0, 7).unwrap()
    );
    assert!(public.media_proofs(&input, 65536).await.unwrap().is_empty());
}
