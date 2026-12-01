use super::*;
use crate::engine::{Budget, Engine, Span};
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;
use std::sync::Arc;

const TYPE: u32 = 1;
const CHILD: u32 = 10;
const PARENT: u32 = 11;
const INVERSE: u32 = 12;
const EDGE: u32 = 13;
const MARK: u32 = 14;
const ALERT: u32 = 15;
const TENANT: TenantId = TenantId(3);

fn class(route: u16) -> ConceptId {
    ConceptId::new(route, 7).unwrap()
}
fn class_obj(route: u16) -> EncodedValue {
    EncodedValue::node(NodeId::Concept(class(route)))
}
fn entity(n: u64) -> NodeId {
    NodeId::Entity(EntityId::new(0, n).unwrap())
}
fn triple(s: NodeId, p: u32, o: EncodedValue) -> Triple {
    Triple {
        subject: s,
        predicate: PredId::new(p),
        object: o,
    }
}
fn atom(p: u32, s: Term, o: Term) -> Atom {
    Atom {
        predicate: PredId::new(p),
        subject: s,
        object: o,
    }
}
fn node(n: u64) -> EncodedValue {
    EncodedValue::node(entity(n))
}
fn schema() -> OntologyDefinition {
    let mut model = OntologyDefinition::new(1, TYPE);
    let raw = |n| u64::from_be_bytes(class(n).to_be_bytes());
    for route in 1..=4 {
        model
            .tbox
            .classes
            .insert(raw(route), format!("class-{route}"));
    }
    // A diamond and a separate class whose low 32 bits are identical.
    model.tbox.subclass = vec![(raw(1), raw(2)), (raw(2), raw(3)), (raw(1), raw(3))];
    for p in [TYPE, CHILD, PARENT, INVERSE, EDGE, MARK, ALERT] {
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
    model.rbox.subproperty.push((CHILD, PARENT));
    model.rbox.inverses.push((PARENT, INVERSE));
    model
}

fn change(t: Triple, id: u64, kind: ChangeKind) -> FactChange {
    FactChange {
        kind,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(0, id).unwrap(),
                tenant: TENANT,
                namespace: "test".into(),
                kind: FactKind::Stated,
                trust: TrustTier::ExternalUntrusted,
                policy_tags: Arc::default(),
            },
            subject: t.subject,
            predicate: t.predicate,
            object: t.object,
            valid: ValidInterval::new(TimestampNs(-10), Some(TimestampNs(20))).unwrap(),
            confidence: Confidence::from_bits(0x3c00).unwrap(),
            props_ref: None,
        },
    }
}

#[test]
fn class_ordinals_domain_range_and_inverse_projection_are_lossless() {
    let mut schema = schema();
    schema.tbox.predicates.get_mut(&PARENT).unwrap().domain =
        Some(u64::from_be_bytes(class(1).to_be_bytes()));
    schema.tbox.predicates.get_mut(&INVERSE).unwrap().domain =
        Some(u64::from_be_bytes(class(4).to_be_bytes()));
    let model = schema.compile(Default::default()).unwrap();
    let program = Program::compile(&model, vec![], Default::default()).unwrap();
    let members = program.class_descendants(class(3)).unwrap();
    assert_eq!(members.len(), 3);
    for i in 1..=4 {
        let rank = program.class_ordinal(class(i)).unwrap();
        assert_eq!(program.ordinal_class(rank), Some(class(i)));
        assert_eq!(members.contains(rank), i < 4);
    }
    let source = triple(entity(20), CHILD, node(21));
    let rows = program.rewrite(&source);
    let expected = BTreeSet::from([
        source,
        triple(entity(20), PARENT, node(21)),
        triple(entity(21), INVERSE, node(20)),
        triple(entity(20), TYPE, class_obj(1)),
        triple(entity(20), TYPE, class_obj(2)),
        triple(entity(20), TYPE, class_obj(3)),
        triple(entity(21), TYPE, class_obj(4)),
    ]);
    assert_eq!(rows, expected);
    assert!(program.source_predicates(PredId::new(TYPE)).contains(CHILD));
}

#[test]
fn subclass_subproperty_and_inverse_deltas_drive_recursive_rules_and_retract() {
    let model = schema().compile(Default::default()).unwrap();
    let x = Term::Var(0);
    let y = Term::Var(1);
    let class3 = Term::Const(class_obj(3));
    let seed = |p| {
        if p == TYPE {
            atom(TYPE, x, class3)
        } else {
            atom(p, x, y)
        }
    };
    let reach = |s| atom(MARK, s, class3);
    for (logical, source, root) in [
        (TYPE, triple(entity(1), TYPE, class_obj(1)), 1),
        (PARENT, triple(entity(1), CHILD, node(9)), 1),
        (INVERSE, triple(entity(9), CHILD, node(1)), 1),
    ] {
        let rules = vec![
            Rule {
                id: "seed".into(),
                head: reach(x),
                body: vec![seed(logical)],
            },
            Rule {
                id: "walk".into(),
                head: reach(y),
                body: vec![reach(x), atom(EDGE, x, y)],
            },
            Rule {
                id: "report".into(),
                head: atom(ALERT, x, class3),
                body: vec![reach(x)],
            },
        ];
        let program = Program::compile(&model, rules, Default::default()).unwrap();
        let layers: Vec<_> = program.strata().iter().map(|l| l.recursive).collect();
        assert_eq!(layers, [true, false]);
        let mut engine = Engine::default();
        let seed = change(source, 42, ChangeKind::Insert);
        let a = change(triple(entity(root), EDGE, node(2)), 2, ChangeKind::Insert);
        let b = change(triple(entity(2), EDGE, node(root)), 3, ChangeKind::Insert);
        engine.apply(&program, &[a, b], &Budget::default()).unwrap();
        assert!(engine.inferred().is_empty());
        engine
            .apply(&program, std::slice::from_ref(&seed), &Budget::default())
            .unwrap();
        assert_eq!(
            engine.inferred_for(&triple(entity(2), ALERT, class_obj(3))),
            [Span {
                start: -10,
                end: Some(20)
            }]
        );
        engine
            .apply(
                &program,
                &[FactChange {
                    kind: ChangeKind::Retract,
                    ..seed
                }],
                &Budget::default(),
            )
            .unwrap();
        assert!(engine.inferred().is_empty());
    }
}

#[test]
fn compiler_rejects_unbound_head_unknown_predicate_and_budget_exhaustion() {
    let model = schema().compile(Default::default()).unwrap();
    let rule = Rule {
        id: "bad".into(),
        head: atom(MARK, Term::Var(9), Term::Var(1)),
        body: vec![atom(EDGE, Term::Var(0), Term::Var(1))],
    };
    assert!(matches!(
        Program::compile(&model, vec![rule.clone()], Default::default()),
        Err(ProgramError::Invalid(_))
    ));
    let mut unknown = rule;
    unknown.head = atom(999, Term::Var(0), Term::Var(1));
    assert!(matches!(
        Program::compile(&model, vec![unknown], Default::default()),
        Err(ProgramError::Invalid(_))
    ));
    assert!(matches!(
        Program::compile(
            &model,
            vec![],
            HierarchyBudget {
                max_work: 1,
                ..Default::default()
            }
        ),
        Err(ProgramError::Budget(_))
    ));
}

#[test]
fn inferred_subproperty_dependency_closes_the_mutual_scc_before_its_consumer() {
    let model = schema().compile(Default::default()).unwrap();
    let x = Term::Var(0);
    let y = Term::Var(1);
    let rule = |id: &str, head, source| Rule {
        id: id.into(),
        head: atom(head, x, y),
        body: vec![atom(source, x, y)],
    };
    let rules = vec![
        rule("a", ALERT, MARK),
        rule("b", CHILD, MARK),
        rule("c", MARK, PARENT),
    ];
    let program = Program::compile(&model, rules, Default::default()).unwrap();
    let strata = program.strata();
    assert_eq!(strata.len(), 2);
    assert!(strata[0].recursive);
    assert_eq!(strata[0].rules, [1, 2]);
    assert!(!strata[1].recursive);
    assert_eq!(strata[1].rules, [0]);
}

#[test]
fn rewrite_stops_before_the_next_candidate_on_budget_exhaustion() {
    let model = schema().compile(Default::default()).unwrap();
    let program = Program::compile(&model, vec![], Default::default()).unwrap();
    let mut left = 1usize;
    let result = program.try_rewrite(&triple(entity(1), CHILD, node(2)), || {
        left = left.checked_sub(1).ok_or("exhausted")?;
        Ok(())
    });
    assert_eq!(result, Err("exhausted"));
}

struct Access;
#[async_trait]
impl SecurityEvaluator for Access {
    async fn historical_grants(
        &self,
        ctx: &AuthContext,
        rows: &[FactHandle],
    ) -> Result<HistoryGrants> {
        HistoryGrants::time_invariant(&self.filter_facts(ctx, rows).await?, rows.len())
    }
    async fn filter_facts(&self, ctx: &AuthContext, facts: &[FactHandle]) -> Result<RoaringBitmap> {
        Ok(facts
            .iter()
            .enumerate()
            .filter(|(_, f)| f.namespace == ctx.namespace)
            .map(|(i, _)| i as u32)
            .collect())
    }
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Ok(RoaringBitmap::new())
    }
}

#[test]
fn l1_reads_a_schema_zero_branch_without_a_registered_ontology() {
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let db = LocalStorage::open(dir.path(), []).unwrap();
        let branch = db.ensure_main(TENANT).unwrap();
        let snapshot = SnapshotView {
            commit: db.read_manifest(&branch, None).await.unwrap().commit,
            branch,
            valid_at: None,
        };
        let ctx = AuthContext {
            snapshot,
            principal: "reader".into(),
            namespace: "test".into(),
            policy_tags: Default::default(),
        };
        let model = OntologyDefinition::default()
            .compile(Default::default())
            .unwrap();
        let program = Program::compile(&model, vec![], Default::default()).unwrap();
        let query = L1Query {
            subject: None,
            predicate: PredId::new(CHILD),
            object: None,
        };
        assert!(
            program
                .query_l1(&db, &db, &Access, &ctx, query, Default::default())
                .await
                .unwrap()
                .is_empty()
        );
    });
}

#[test]
fn l1_query_reads_pos_and_spo_at_pinned_epoch_without_materialising() {
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let db = LocalStorage::open(dir.path(), [PredId::new(CHILD), PredId::new(TYPE)]).unwrap();
        let branch = db.ensure_main(TENANT).unwrap();
        let schema = schema();
        db.register_ontology(TENANT, &schema).unwrap();
        let mut next = db.read_manifest(&branch, None).await.unwrap();
        let expected_head = next.commit;
        next.commit = CommitEpoch(expected_head.0 + 1);
        next.schema = SchemaEpoch(schema.epoch);
        db.commit_manifest(ManifestDelta {
            expected_head,
            next,
        })
        .await
        .unwrap();
        let source = change(triple(entity(1), CHILD, node(9)), 1, ChangeKind::Insert);
        let inverse = change(triple(entity(9), INVERSE, node(2)), 2, ChangeKind::Insert);
        let membership = change(triple(entity(4), TYPE, class_obj(1)), 4, ChangeKind::Insert);
        let mut hidden = change(triple(entity(3), PARENT, node(9)), 3, ChangeKind::Insert);
        hidden.fact.handle.namespace = "private".into();
        let commit = db
            .apply_batch(
                WriteBatch {
                    changes: vec![source, inverse, hidden, membership],
                    ..Default::default()
                },
                WriteOptions {
                    branch: branch.clone(),
                    expected_head: None,
                },
            )
            .await
            .unwrap();
        let ctx = AuthContext {
            snapshot: SnapshotView {
                branch: branch.clone(),
                commit,
                valid_at: Some(TimestampNs(0)),
            },
            principal: "reader".into(),
            namespace: "test".into(),
            policy_tags: Default::default(),
        };
        let program = Program::compile(
            &schema.compile(Default::default()).unwrap(),
            vec![],
            Default::default(),
        )
        .unwrap();
        let query = L1Query {
            subject: None,
            predicate: PredId::new(PARENT),
            object: Some(node(9)),
        };
        let results = program
            .query_l1(&db, &db, &Access, &ctx, query, Default::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(
            results
                .into_iter()
                .map(|r| r.logical.subject)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([entity(1), entity(2)])
        );
        assert_eq!(
            db.read_manifest(&branch, None).await.unwrap().commit,
            commit
        );
        // One probe, one authorized Stated row and one ancestry bitmap lookup,
        // irrespective of the number of intermediate classes.
        let types = program
            .query_l1(
                &db,
                &db,
                &Access,
                &ctx,
                L1Query {
                    predicate: PredId::new(TYPE),
                    subject: None,
                    object: Some(class_obj(3)),
                },
                L1QueryBudget {
                    max_work: 3,
                    max_results: 1,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(types.len(), 1);
        assert_eq!(types[0].logical, triple(entity(4), TYPE, class_obj(3)));
        assert_eq!(types[0].source.fact.object, class_obj(1));
        let membership_query = L1Query {
            subject: Some(entity(4)),
            predicate: PredId::new(TYPE),
            object: Some(class_obj(3)),
        };
        let mut revised = change(
            triple(entity(4), TYPE, class_obj(1)),
            44,
            ChangeKind::Insert,
        );
        revised.fact.handle.namespace = "private".into();
        revised.fact.handle.policy_tags = Arc::new(PolicyTagSet::from(["restricted".into()]));
        revised.fact.handle.trust = TrustTier::SystemVerified;
        let replacement = revised.fact.handle.clone();
        let epoch2 = db
            .apply_batch(
                WriteBatch {
                    changes: vec![revised],
                    ..Default::default()
                },
                WriteOptions {
                    branch: branch.clone(),
                    expected_head: Some(commit),
                },
            )
            .await
            .unwrap();
        let mut latest = ctx.clone();
        latest.snapshot.commit = epoch2;
        assert!(
            program
                .query_l1(
                    &db,
                    &db,
                    &Access,
                    &latest,
                    membership_query,
                    Default::default()
                )
                .await
                .unwrap()
                .is_empty()
        );
        latest.namespace = "private".into();
        let new = program
            .query_l1(
                &db,
                &db,
                &Access,
                &latest,
                membership_query,
                Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(new.len(), 1);
        assert_eq!(new[0].source.fact.handle, replacement);
        let old = program
            .query_l1(
                &db,
                &db,
                &Access,
                &ctx,
                membership_query,
                Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].source.fact.handle, types[0].source.fact.handle);
        for limit in [
            L1QueryBudget {
                max_bytes: 0,
                ..Default::default()
            },
            L1QueryBudget {
                timeout: std::time::Duration::ZERO,
                ..Default::default()
            },
        ] {
            assert!(
                program
                    .query_l1(&db, &db, &Access, &ctx, membership_query, limit)
                    .await
                    .is_err()
            );
        }
        let later = AuthContext {
            snapshot: SnapshotView {
                valid_at: Some(TimestampNs(20)),
                ..ctx.snapshot.clone()
            },
            ..ctx.clone()
        };
        assert!(
            program
                .query_l1(&db, &db, &Access, &later, query, Default::default())
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            program
                .query_l1(
                    &db,
                    &db,
                    &Access,
                    &ctx,
                    query,
                    L1QueryBudget {
                        max_work: 1,
                        max_results: 1,
                        ..Default::default()
                    }
                )
                .await
                .is_err()
        );
    })
}
