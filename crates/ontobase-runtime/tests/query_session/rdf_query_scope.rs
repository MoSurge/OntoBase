use super::*;
use ontobase_query::QueryEngine;
use std::collections::BTreeSet;

/// This host opts into an exact namespace/tag scope and additionally imposes
/// an expiry on the public witness. Equal-scope denied rows are streamed past.
struct Guard;

impl Guard {
    fn grant(h: &FactHandle) -> Vec<ValidInterval> {
        match h.id.sequence() {
            2 => vec![ValidInterval::new(TimestampNs(0), Some(TimestampNs(5))).unwrap()],
            22 => vec![ValidInterval::new(TimestampNs(4), Some(TimestampNs(8))).unwrap()],
            _ => vec![],
        }
    }
}

#[async_trait]
impl SecurityEvaluator for Guard {
    async fn authorize_rdf_scope(&self, _: &AuthContext) -> Result<()> {
        Ok(())
    }
    async fn historical_grants(
        &self,
        ctx: &AuthContext,
        rows: &[FactHandle],
    ) -> Result<HistoryGrants> {
        if ctx.principal.as_ref() == "reviewer" {
            return Ok(HistoryGrants::new(vec![
                vec![ValidInterval::new(
                    TimestampNs(i64::MIN),
                    None
                )?];
                rows.len()
            ]));
        }
        Ok(HistoryGrants::new(rows.iter().map(Self::grant).collect()))
    }
    async fn filter_facts(&self, ctx: &AuthContext, rows: &[FactHandle]) -> Result<RoaringBitmap> {
        let t = ctx.snapshot.valid_at.ok_or(Error::PermissionDenied)?;
        Ok(rows
            .iter()
            .enumerate()
            .filter(|(_, h)| {
                ctx.principal.as_ref() == "reviewer" || Self::grant(h).iter().any(|v| v.contains(t))
            })
            .map(|(i, _)| i as u32)
            .collect())
    }
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Ok((0..1024).collect())
    }
}

#[test]
fn rdf_hidden_functional_competitor_probe() {
    for competing in [false, true] {
        conflict_probe(competing);
    }
}

async fn native_rows(session: &QuerySession, predicate: PredId) -> Vec<(i64, Option<i64>)> {
    let t = Template::new(vec![Pattern {
        subject: Slot::Param(0),
        predicate,
        object: Slot::Var(0),
    }])
    .unwrap();
    let plan = session.prepare(&t, &[4]).unwrap();
    let batches = session
        .execute(
            &plan,
            &[EncodedValue::node(node(1))],
            QueryRelation::Ontology,
            Default::default(),
        )
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    batches
        .iter()
        .flat_map(|b| {
            use arrow::array::Array;
            let s = b["valid_start_ns"]
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap();
            let e = b["valid_end_ns"]
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap();
            (0..b.num_rows()).map(move |i| (s.value(i), (!e.is_null(i)).then(|| e.value(i))))
        })
        .collect()
}

fn conflict_probe(competing_subject: bool) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            for disjoint in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let db = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
                let branch = db.ensure_main(TENANT).unwrap();
                let mut model = OntologyDefinition::new(1, 1);
                model.tbox.predicates.insert(
                    SOURCE,
                    Property {
                        name: "one".into(),
                        datatype: Datatype::Node,
                        domain: None,
                        range: None,
                    },
                );
                let [left, right] = [1, 2].map(|i| ConceptId::new(TENANT.0, i).unwrap());
                let role = if disjoint {
                    let key = |c: ConceptId| u64::from_be_bytes(c.to_be_bytes());
                    model.tbox.classes.insert(key(left), "PublicClass".into());
                    model.tbox.classes.insert(key(right), "OtherClass".into());
                    model.tbox.disjoint_classes.push((key(left), key(right)));
                    1
                } else {
                    model.rbox.functional.insert(SOURCE);
                    SOURCE
                };
                db.register_ontology(TENANT, &model).unwrap();
                let mut next = db.read_manifest(&branch, None).await.unwrap();
                let expected_head = next.commit;
                next.commit.0 += 1;
                next.schema = SchemaEpoch(1);
                db.commit_manifest(ManifestDelta {
                    expected_head,
                    next,
                })
                .await
                .unwrap();
                let r = Arc::new(
                    ReasoningSession::open(
                        db.clone(),
                        db.clone(),
                        branch.clone(),
                        None,
                        vec![],
                        Default::default(),
                        Default::default(),
                    )
                    .await
                    .unwrap(),
                );
                let q = QueryEngine::new(
                    db.clone(),
                    db.clone(),
                    r.clone(),
                    Arc::new(Guard),
                    Arc::new(Guard),
                    Default::default(),
                )
                .unwrap();
                let mut public = edge(2, false, 0);
                let mut secret = edge(3, true, 0);
                if disjoint {
                    public.fact.predicate = PredId::new(role);
                    public.fact.object = EncodedValue::node(NodeId::Concept(left));
                    secret.fact.predicate = PredId::new(role);
                    secret.fact.object = EncodedValue::node(NodeId::Concept(right));
                }
                if !competing_subject {
                    secret.fact.subject = node(7);
                }
                let baseline = write(&db, &branch, vec![public.clone()]).await;
                let competing = write(&db, &branch, vec![secret.clone()]).await;
                r.submit_committed(&branch, competing).await.unwrap();
                for (epoch, principal, expected_native, expected_rdf) in [
                    (baseline, "reader", 1, 1),
                    (competing, "reader", 0, 1),
                    (competing, "reviewer", 0, 0),
                ] {
                    let mut ctx = AuthContext {
                        snapshot: SnapshotView {
                            branch: branch.clone(),
                            commit: epoch,
                            valid_at: Some(TimestampNs(1)),
                        },
                        principal: principal.into(),
                        namespace: "graph".into(),
                        policy_tags: Default::default(),
                    };
                    if principal == "reviewer" {
                        ctx.policy_tags.insert("staff".into());
                    }
                    for at in [Some(TimestampNs(1)), None] {
                        ctx.snapshot.valid_at = at;
                        for view in [GovernanceView::Global, GovernanceView::AuthorizedDomain] {
                            let (session, mut rdf)=if view==GovernanceView::Global {
                                (q.open(ctx.clone(),EntailmentRead::ReadMyWrites,GRAPH,Default::default()).await.unwrap(),
                                 q.open_rdf(ctx.clone(),Default::default()).await.unwrap())
                            } else {
                                (q.open_with_view(ctx.clone(),EntailmentRead::ReadMyWrites,GRAPH,Default::default(),view).await.unwrap(),
                                 q.open_rdf_with_view(ctx.clone(),Default::default(),view).await.unwrap())
                            };
                            let p=PredId::new(role);
                            let native=native_rows(&session,p).await;
                            let rows=rdf.materialize(&[p].into()).await.unwrap();
                            let terms=rows.stated.into_iter().filter(|r|r.subject==node(1) && r.predicate==p)
                                .map(|r|(r.valid.start().0,r.valid.end().map(|t|t.0))).collect::<Vec<_>>();
                            let expected=if !competing_subject{1}else if view==GovernanceView::Global {expected_native} else {expected_rdf};
                            println!("disjoint={disjoint} competing={competing_subject} E={} caller={principal} at={at:?} view={view:?} native={native:?} rdf={terms:?}", epoch.0);
                            assert_eq!(native,terms);
                            assert_eq!(native.len(),expected);
                        }
                    }
                }
            }
        });
}

#[test]
fn rdf_alias_and_l1_rewrites_keep_their_authorized_witness_and_slice() {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let db = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
            let branch = db.ensure_main(TENANT).unwrap();
            let mut model = OntologyDefinition::new(1, 1);
            let equality = 5;
            for (id, name) in [(SOURCE, "source"), (PARENT, "parent"), (equality, "sameAs")] {
                model.tbox.predicates.insert(
                    id,
                    Property {
                        name: name.into(),
                        datatype: Datatype::Node,
                        domain: None,
                        range: None,
                    },
                );
            }
            model.rbox.same_as = Some(equality);
            model.rbox.subproperty.push((SOURCE, PARENT));
            db.register_ontology(TENANT, &model).unwrap();
            let mut next = db.read_manifest(&branch, None).await.unwrap();
            let expected_head = next.commit;
            next.schema = SchemaEpoch(1);
            next.commit.0 += 1;
            db.commit_manifest(ManifestDelta {
                expected_head,
                next,
            })
            .await
            .unwrap();
            let r = Arc::new(
                ReasoningSession::open(
                    db.clone(),
                    db.clone(),
                    branch.clone(),
                    None,
                    vec![],
                    Default::default(),
                    Default::default(),
                )
                .await
                .unwrap(),
            );
            let q = QueryEngine::new(
                db.clone(),
                db.clone(),
                r.clone(),
                Arc::new(Guard),
                Arc::new(Guard),
                Default::default(),
            )
            .unwrap();
            let mut alias = edge(22, false, 0);
            alias.fact.predicate = PredId::new(equality);
            let epoch = write(&db, &branch, vec![edge(2, false, 0), alias]).await;
            r.submit_committed(&branch, epoch).await.unwrap();
            let ctx = AuthContext {
                snapshot: SnapshotView {
                    branch,
                    commit: epoch,
                    valid_at: None,
                },
                principal: "reader".into(),
                namespace: "graph".into(),
                policy_tags: Default::default(),
            };
            let mut session = q.open_rdf(ctx, Default::default()).await.unwrap();
            let rows = session
                .materialize(&[PredId::new(PARENT)].into())
                .await
                .unwrap();
            let mut witnesses = rows
                .rewrites
                .iter()
                .map(|(row, path)| {
                    assert_eq!(row.handle.id.sequence(), 2);
                    assert_eq!(row.predicate, PredId::new(PARENT));
                    assert_eq!(row.object, EncodedValue::node(node(2)));
                    (
                        row.subject,
                        row.valid.start().0,
                        row.valid.end().map(|t| t.0),
                        path.iter().map(|h| h.id.sequence()).collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>();
            witnesses.sort();
            assert_eq!(
                witnesses,
                [
                    (node(1), 0, Some(5), vec![]),
                    (node(22), 4, Some(5), vec![22])
                ]
            );
        });
}
#[async_trait]
impl FederationProvider for Guard {
    async fn resolve_table_provider(&self, _: &VirtualMappingId) -> Result<TableHandle> {
        Err(Error::PermissionDenied)
    }
}

#[derive(Debug, Eq, PartialEq)]
struct Report {
    stated: Vec<(u64, i64, Option<i64>)>,
    slices: Vec<ProofSlice>,
    visits_left: usize,
}
type ProofSlice = (i64, Option<i64>, Vec<(Vec<u64>, u16)>);

async fn run(shadow: bool) -> Report {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
    let branch = db.ensure_main(TENANT).unwrap();
    install_schema(&db, &branch).await;
    let atom = |p| Atom {
        predicate: PredId::new(p),
        subject: Term::Var(0),
        object: Term::Var(1),
    };
    let reasoner = Arc::new(
        ReasoningSession::open(
            db.clone(),
            db.clone(),
            branch.clone(),
            None,
            vec![Rule {
                id: "copied".into(),
                head: atom(DERIVED),
                body: vec![atom(PARENT)],
            }],
            Default::default(),
            Default::default(),
        )
        .await
        .unwrap(),
    );
    let q = QueryEngine::new(
        db.clone(),
        db.clone(),
        reasoner.clone(),
        Arc::new(Guard),
        Arc::new(Guard),
        Default::default(),
    )
    .unwrap();
    let mut stated = edge(2, false, 0);
    stated.fact.confidence = Confidence::from_bits(0x3800).unwrap();
    let mut edits = vec![stated.clone()];
    if shadow {
        for i in 100..260 {
            edits.push(edge(i, i % 2 == 0, 0));
        }
    }
    let cut = write(&db, &branch, edits).await;
    reasoner.submit_committed(&branch, cut).await.unwrap();
    let ctx = AuthContext {
        snapshot: SnapshotView {
            branch: branch.clone(),
            commit: cut,
            valid_at: None,
        },
        principal: "reader".into(),
        namespace: "graph".into(),
        policy_tags: Default::default(),
    };
    let b = ReasoningBudget {
        max_candidates: 1500,
        ..Default::default()
    };
    let mut session = q.open_rdf(ctx.clone(), b).await.unwrap();
    let initial = session.materialize(&BTreeSet::new()).await.unwrap();
    assert_eq!(initial.stated.len(), 1);
    assert_eq!(initial.stated[0].valid.end(), Some(TimestampNs(5)));
    assert!(initial.terms.is_empty());
    assert_eq!(initial.proofs.len(), 1);
    let before = db.entailed_checkpoint(&branch, None).await.unwrap();
    stated.fact.handle.id = FactId::new(TENANT.0, 22).unwrap();
    stated.fact.confidence = Confidence::from_bits(0x3a00).unwrap();
    let proposed = RdfMemberChange {
        change: stated,
        terms: Bytes::from_static(b"member-22"),
    };
    let rows = session
        .preview(&[proposed], &BTreeSet::new())
        .await
        .unwrap();
    assert_eq!(rows.terms.len(), 1);
    assert_eq!(
        rows.terms[&FactId::new(TENANT.0, 22).unwrap()],
        Bytes::from_static(b"member-22")
    );
    assert_eq!(db.read_manifest(&branch, None).await.unwrap().commit, cut);
    assert_eq!(db.entailed_checkpoint(&branch, None).await.unwrap(), before);
    assert!(
        db.rdf_members(&ctx.snapshot, &[FactId::new(TENANT.0, 22).unwrap()])
            .await
            .unwrap()[0]
            .is_none()
    );
    let mut report = Report {
        stated: rows
            .stated
            .iter()
            .map(|r| {
                (
                    r.handle.id.sequence(),
                    r.valid.start().0,
                    r.valid.end().map(|t| t.0),
                )
            })
            .collect(),
        slices: vec![],
        visits_left: session.remaining_budget().unwrap().max_candidates,
    };
    for proof in rows.proofs {
        assert!(proof.explanation.complete);
        let mut leaves = proof
            .explanation
            .proofs
            .iter()
            .zip(proof.confidence.iter())
            .map(|(p, c)| {
                (
                    p.leaves.iter().map(|id| id.sequence()).collect::<Vec<_>>(),
                    c.to_bits(),
                )
            })
            .collect::<Vec<_>>();
        leaves.sort();
        report.slices.push((
            proof.valid.start().0,
            proof.valid.end().map(|t| t.0),
            leaves,
        ));
    }
    assert_eq!(
        report.slices,
        [
            (0, Some(4), vec![(vec![2], 0x3800)]),
            (4, Some(5), vec![(vec![2], 0x3800), (vec![22], 0x3a00)]),
            (5, Some(8), vec![(vec![22], 0x3a00)]),
        ]
    );
    report
}

#[test]
fn rdf_paired_scope_ignores_same_predicate_hidden_candidates_and_previews_without_publication() {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            assert_eq!(run(false).await, run(true).await);
        });
}
