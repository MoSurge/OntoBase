use super::*;
use ontobase_query::federation::{HISTORY_END, HISTORY_START};
use ontobase_segment::SegmentReader;
use std::sync::Mutex;

const ALT: u32 = 5;
const EQUIVALENT: u32 = 6;

fn interval(from: i64, until: i64) -> ValidInterval {
    ValidInterval::new(TimestampNs(from), Some(TimestampNs(until))).unwrap()
}

struct Temporal {
    ordinals: HashMap<SegmentId, RoaringBitmap>,
    instants: Mutex<Vec<Option<TimestampNs>>>,
}
impl Temporal {
    fn grants(f: &FactHandle) -> ValidInterval {
        match f.id.sequence() {
            30 => interval(0, 5),
            31 => interval(4, 8),
            40 => interval(1, 3),
            41 => interval(3, 7),
            42 => interval(2, 4),
            _ => ValidInterval::ALL,
        }
    }
}
#[async_trait]
impl SecurityEvaluator for Temporal {
    async fn filter_facts(&self, ctx: &AuthContext, facts: &[FactHandle]) -> Result<RoaringBitmap> {
        self.instants.lock().unwrap().push(ctx.snapshot.valid_at);
        let at = ctx.snapshot.valid_at.ok_or(Error::PermissionDenied)?;
        Ok(facts
            .iter()
            .enumerate()
            .filter(|(_, f)| f.tenant == ctx.snapshot.branch.tenant && Self::grants(f).contains(at))
            .map(|(i, _)| i as u32)
            .collect())
    }
    async fn historical_grants(
        &self,
        ctx: &AuthContext,
        facts: &[FactHandle],
    ) -> Result<HistoryGrants> {
        assert_eq!(ctx.snapshot.valid_at, None);
        Ok(HistoryGrants::new(
            facts
                .iter()
                .map(|f| {
                    (f.tenant == ctx.snapshot.branch.tenant)
                        .then(|| Self::grants(f))
                        .into_iter()
                        .collect()
                })
                .collect(),
        ))
    }
    async fn allowed_ordinals(&self, _: &AuthContext, id: SegmentId) -> Result<RoaringBitmap> {
        self.ordinals
            .get(&id)
            .cloned()
            .ok_or(Error::PermissionDenied)
    }
}

fn assertion(id: u64, s: u64, p: u32, o: u64) -> FactChange {
    let mut change = edge(o, false, 0);
    change.fact.subject = node(s);
    change.fact.predicate = PredId::new(p);
    change.fact.handle.id = FactId::new(TENANT.0, id).unwrap();
    change.fact.valid = interval(0, 10);
    change
}

/// Use a bound object to distinguish a hidden endpoint from an empty relation.
async fn windows(
    session: &QuerySession,
    relation: QueryRelation,
    predicate: u32,
    obj: u64,
) -> Vec<(i64, i64)> {
    let template = Template::new(vec![Pattern {
        subject: Slot::Const(EncodedValue::node(node(1))),
        predicate: PredId::new(predicate),
        object: Slot::Const(EncodedValue::node(node(obj))),
    }])
    .unwrap();
    let plan = session.prepare(&template, &[2]).unwrap();
    let mut stream = session
        .execute(&plan, &[], relation, Default::default())
        .unwrap();
    let mut windows = vec![];
    while let Some(batch) = stream.try_next().await.unwrap() {
        let a = batch["valid_start_ns"]
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        let b = batch["valid_end_ns"]
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        windows.extend(a.values().iter().copied().zip(b.values().iter().copied()));
    }
    windows.sort_unstable();
    windows
}

#[test]
fn certified_history_intersects_each_witness_and_unions_authorized_proofs() {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let temp = tempfile::tempdir().unwrap();
            let db = Arc::new(LocalStorage::open(temp.path(), []).unwrap());
            let branch = db.ensure_main(TENANT).unwrap();
            let mut model = OntologyDefinition::new(1, 1);
            for p in SOURCE..=EQUIVALENT {
                model.tbox.predicates.insert(
                    p,
                    Property {
                        name: format!("p{p}"),
                        datatype: Datatype::Node,
                        domain: None,
                        range: None,
                    },
                );
            }
            model.rbox.subproperty.push((SOURCE, PARENT));
            model.rbox.same_as = Some(EQUIVALENT);
            db.register_ontology(TENANT, &model).unwrap();
            let mut next = db.read_manifest(&branch, None).await.unwrap();
            let expected_head = next.commit;
            next.commit.0 += 1;
            next.schema = SchemaEpoch(1);
            db.commit_manifest(ManifestDelta {
                next,
                expected_head,
            })
            .await
            .unwrap();
            let atom = |p| Atom {
                predicate: PredId::new(p),
                subject: Term::Var(0),
                object: Term::Var(1),
            };
            let rules = [PARENT, ALT].map(|p| Rule {
                id: format!("rule-{p}"),
                head: atom(DERIVED),
                body: vec![atom(p)],
            });
            let reasoner = Arc::new(
                ReasoningSession::open(
                    db.clone(),
                    db.clone(),
                    branch.clone(),
                    None,
                    rules.into(),
                    Default::default(),
                    Default::default(),
                )
                .await
                .unwrap(),
            );
            let member = assertion(30, 1, SOURCE, 2);
            let cut = write(
                &db,
                &branch,
                vec![
                    member.clone(),
                    assertion(31, 1, ALT, 2),
                    assertion(35, 1, SOURCE, 7),
                    assertion(40, 8, EQUIVALENT, 1),
                    assertion(41, 8, EQUIVALENT, 9),
                    assertion(42, 9, EQUIVALENT, 1),
                ],
            )
            .await;
            reasoner.submit_committed(&branch, cut).await.unwrap();
            let sealed = db
                .compact(&branch, Default::default())
                .await
                .unwrap()
                .snapshot;
            reasoner
                .submit_committed(&branch, sealed.commit)
                .await
                .unwrap();
            let mut masks = HashMap::new();
            let mut denied = false;
            for &id in sealed.segments.iter() {
                let seg = db.open_segment(id).await.unwrap();
                let mut mask: RoaringBitmap = (0..seg.node_count).collect();
                if let Some(hidden) = SegmentReader::open(&seg).unwrap().ordinal(node(7)).unwrap() {
                    assert!(mask.remove(hidden.0));
                    denied = true;
                }
                masks.insert(id, mask);
            }
            assert!(denied);
            let table = TableHandle {
                mapping: VirtualMappingId("tab".into()),
                provider: "arrow".into(),
                resource: "r".into(),
                columns: Arc::from([ColumnMeta {
                    name: "amount".into(),
                    value_type: ValueType::Int64,
                    nullable: false,
                }]),
            };
            let old = Arc::new(Plugins {
                table: table.clone(),
                ordinals: masks.clone(),
                fact_checks: 0.into(),
                ordinal_checks: 0.into(),
                resolutions: 0.into(),
            });
            let security = Arc::new(Temporal {
                ordinals: masks,
                instants: Mutex::new(vec![]),
            });
            let app = OntoBaseBuilder {
                storage: db.clone(),
                catalog: db.clone(),
                reasoner: reasoner.clone(),
                security: security.clone(),
                federation: old.clone(),
                action_runtime: old.clone(),
            }
            .build();
            let engine = app.query_engine(Default::default()).unwrap();
            let mut ctx = AuthContext {
                principal: "temporal".into(),
                namespace: "graph".into(),
                policy_tags: Default::default(),
                snapshot: SnapshotView {
                    branch: branch.clone(),
                    commit: sealed.commit,
                    valid_at: None,
                },
            };
            let history = engine
                .open(
                    ctx.clone(),
                    EntailmentRead::ReadMyWrites,
                    GRAPH,
                    Default::default(),
                )
                .await
                .unwrap();
            let mut certified = Vec::new();
            for (rel, p, expected) in [
                (QueryRelation::Graph, SOURCE, (0, 5)),
                (QueryRelation::Ontology, PARENT, (0, 5)),
                (QueryRelation::Ontology, DERIVED, (0, 8)),
            ] {
                let spans = windows(&history, rel, p, 2).await;
                assert_eq!(spans, [expected]);
                certified.push((rel, p, spans));
                assert!(windows(&history, rel, p, 7).await.is_empty());
            }
            assert!(security.instants.lock().unwrap().is_empty());
            let mut registry = FederationRegistry::default();
            let batch = RecordBatch::try_new(
                arrow_schema(&table).unwrap(),
                vec![Arc::new(Int64Array::from(vec![42]))],
            )
            .unwrap();
            registry
                .register(
                    &sealed,
                    table.clone(),
                    vec![FederatedBatch {
                        batch,
                        evidence: vec![RowEvidence {
                            fact: member.fact.handle,
                            valid: member.fact.valid,
                        }],
                    }],
                )
                .unwrap();
            let mounted = history
                .resolve_table(&registry, &table.mapping)
                .await
                .unwrap();
            let data: Vec<_> = mounted
                .scan_plan(None, None)
                .unwrap()
                .execute(0, Arc::new(TaskContext::default()))
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            assert_eq!(data.len(), 1);
            assert_eq!(data[0].num_rows(), 1);
            for (name, value) in [(HISTORY_START, 0), (HISTORY_END, 5), ("amount", 42)] {
                assert_eq!(
                    data[0][name]
                        .as_any()
                        .downcast_ref::<Int64Array>()
                        .unwrap()
                        .value(0),
                    value
                );
            }
            let projected = app
                .alias_facts(&ctx, node(8))
                .await
                .unwrap()
                .into_iter()
                .filter(|r| r.fact.handle.id.sequence() == 30)
                .map(|r| {
                    (
                        r.fact.valid,
                        r.path.iter().map(|h| h.id.sequence()).collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(
                projected,
                [(interval(1, 3), vec![40]), (interval(3, 4), vec![41, 42])]
            );
            assert!(matches!(
                reasoner.alias_facts(&ctx, node(128), old.as_ref()).await,
                Err(Error::Unsupported { .. })
            ));
            assert!(matches!(
                registry
                    .resolve(old.as_ref(), old.clone(), &sealed, &ctx, &table.mapping)
                    .await,
                Err(Error::Unsupported { .. })
            ));
            let legacy = OntoBaseBuilder {
                storage: db.clone(),
                catalog: db.clone(),
                reasoner: reasoner.clone(),
                security: old.clone(),
                federation: old.clone(),
                action_runtime: old,
            }
            .build();
            assert!(matches!(
                legacy
                    .query_engine(Default::default())
                    .unwrap()
                    .open(
                        ctx.clone(),
                        EntailmentRead::ReadMyWrites,
                        GRAPH,
                        Default::default()
                    )
                    .await,
                Err(Error::Unsupported { .. })
            ));
            for t in -1..=11 {
                ctx.snapshot.valid_at = Some(TimestampNs(t));
                security.instants.lock().unwrap().clear();
                let point = engine
                    .open(
                        ctx.clone(),
                        EntailmentRead::ReadMyWrites,
                        GRAPH,
                        Default::default(),
                    )
                    .await
                    .unwrap();
                for (rel, p, spans) in &certified {
                    let expected: Vec<_> = spans
                        .iter()
                        .filter(|&&(start, end)| (start..end).contains(&t))
                        .map(|_| (t, t + 1))
                        .collect();
                    assert_eq!(windows(&point, *rel, *p, 2).await, expected);
                    assert!(windows(&point, *rel, *p, 7).await.is_empty());
                }
                let aliases = app.alias_facts(&ctx, node(8)).await.unwrap();
                let member = aliases.iter().find(|r| r.fact.handle.id.sequence() == 30);
                let certified_path = projected
                    .iter()
                    .find(|(valid, _)| valid.contains(TimestampNs(t)))
                    .map(|(_, path)| path.clone());
                assert_eq!(
                    member.map(|r| r.path.iter().map(|h| h.id.sequence()).collect::<Vec<_>>()),
                    certified_path
                );
                assert_eq!(
                    member.map(|r| r.fact.valid),
                    certified_path.map(|_| interval(t, t + 1))
                );
                let federated = point
                    .resolve_table(&registry, &table.mapping)
                    .await
                    .unwrap();
                let batches: Vec<_> = federated
                    .scan_plan(None, None)
                    .unwrap()
                    .execute(0, Arc::new(TaskContext::default()))
                    .unwrap()
                    .try_collect()
                    .await
                    .unwrap();
                assert_eq!(
                    batches.iter().map(RecordBatch::num_rows).sum::<usize>(),
                    usize::from((0..5).contains(&t))
                );
                let observed = security.instants.lock().unwrap();
                assert!(!observed.is_empty());
                assert!(observed.iter().all(|&at| at == ctx.snapshot.valid_at));
            }
            ctx.snapshot.commit = cut;
            let tiny = ReasoningBudget {
                max_candidates: 0,
                ..Default::default()
            };
            // A cold historical alias read recovers request-owned state.
            // A zero-candidate head lookup can only succeed if the writer's
            // already-materialized head remains cached after that recovery.
            ctx.snapshot.valid_at = None;
            assert!(!app.alias_facts(&ctx, node(8)).await.unwrap().is_empty());
            let mut head = ctx.clone();
            head.snapshot.commit = sealed.commit;
            engine
                .open(head, EntailmentRead::ReadMyWrites, GRAPH, tiny)
                .await
                .unwrap();
            assert!(matches!(
                engine
                    .open(ctx.clone(), EntailmentRead::ReadMyWrites, GRAPH, tiny)
                    .await,
                Err(Error::ReasoningBudget { .. })
            ));
            ctx.snapshot.valid_at = Some(TimestampNs(3));
            let historic = engine
                .open(ctx, EntailmentRead::ReadMyWrites, GRAPH, Default::default())
                .await
                .unwrap();
            assert_eq!(
                windows(&historic, QueryRelation::Ontology, DERIVED, 2).await,
                [(3, 4)]
            );
        });
}
