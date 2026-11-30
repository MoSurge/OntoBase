use super::*;
use crate::program::{Atom, Program, Rule, Term, Triple};
use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, HierarchyBudget, OntologyDefinition, Property};
use ontobase_traits::{
    ChangeKind, Confidence, EncodedValue, FactChange, FactId, FactKind, TenantId, TrustTier,
    ValidInterval,
};
use proptest::prelude::*;

const EQ: u32 = 5;
fn node(n: u64) -> NodeId {
    NodeId::Entity(EntityId::new(1, n).unwrap())
}
fn atom(p: u32, x: u8, y: u8) -> Atom {
    Atom {
        predicate: PredId::new(p),
        subject: Term::Var(x),
        object: Term::Var(y),
    }
}
fn role(id: u32) -> Property {
    Property {
        name: format!("p{id}"),
        datatype: Datatype::Node,
        domain: None,
        range: None,
    }
}
fn program(rules: Vec<Rule>) -> Program {
    let mut schema = OntologyDefinition::new(1, 99);
    for i in 1..=EQ {
        schema.tbox.predicates.insert(i, role(i));
    }
    schema.rbox.same_as = Some(EQ);
    let budget = HierarchyBudget::default();
    Program::compile(&schema.compile(budget).unwrap(), rules, budget).unwrap()
}
fn fact(p: u32, s: u64, o: u64, start: i64, end: Option<i64>) -> FactRecord {
    FactRecord {
        handle: FactHandle {
            id: FactId::new(1, (p as u64) * 1_000_000 + s * 1000 + o).unwrap(),
            tenant: TenantId(7),
            namespace: "public".into(),
            kind: FactKind::Stated,
            trust: TrustTier::UserDirect,
            policy_tags: Default::default(),
        },
        subject: node(s),
        predicate: PredId::new(p),
        object: EncodedValue::node(node(o)),
        valid: ValidInterval::new(TimestampNs(start), end.map(TimestampNs)).unwrap(),
        confidence: Confidence::ONE,
        props_ref: None,
    }
}
fn apply(
    e: &mut Engine,
    p: &Program,
    kind: ChangeKind,
    rows: impl IntoIterator<Item = FactRecord>,
) {
    let batch: Vec<_> = rows
        .into_iter()
        .map(|fact| FactChange { kind, fact })
        .collect();
    e.apply(p, &batch, &Budget::default()).unwrap();
}
fn members(e: &Engine, id: u64, at: i64) -> BTreeSet<NodeId> {
    e.alias_facts(node(id), at, |_| true, &Budget::default())
        .unwrap()
        .into_iter()
        .map(|a| a.fact.subject)
        .collect()
}
fn fused(e: &Engine, id: u64, at: i64) -> bool {
    e.equivalence.slice(at).is_some_and(|s| {
        s.canonical
            .get(&node(id))
            .is_some_and(|k| matches!(s.clusters.get(k), Some(Cluster::Fused(_))))
    })
}

#[test]
fn week12_identity_definitions_require_an_existing_equivalence_path() {
    let mut schema = OntologyDefinition::new(1, 99);
    for i in 1..=EQ {
        schema.tbox.predicates.insert(i, role(i));
    }
    schema.rbox.same_as = Some(EQ);
    let b = HierarchyBudget::default();
    let compile = |s: &OntologyDefinition, r| Program::compile(&s.compile(b).unwrap(), r, b);
    let nonidentity = Rule {
        id: "invent".into(),
        head: atom(EQ, 0, 2),
        body: vec![atom(EQ, 0, 1), atom(1, 1, 2)],
    };
    assert!(compile(&schema, vec![nonidentity]).is_err());
    schema.rbox.chains.insert(EQ, vec![vec![EQ, 1]]);
    assert!(compile(&schema, vec![]).is_err());
    schema.rbox.chains.clear();
    schema.rbox.subproperty.extend([(1, 2), (2, EQ)]);
    assert!(compile(&schema, vec![]).is_err());
    schema.rbox.subproperty.clear();
    schema.rbox.inverses.push((EQ, 2));
    assert!(compile(&schema, vec![]).is_err());
    schema.rbox.inverses.clear();
    schema.rbox.subproperty.push((EQ, 2));
    schema.rbox.symmetric.insert(EQ);
    schema.rbox.transitive.insert(EQ);
    schema.rbox.chains.insert(EQ, vec![vec![EQ, EQ]]);
    let reflexive = Rule {
        id: "reflexive".into(),
        head: atom(EQ, 0, 0),
        body: vec![atom(1, 0, 1)],
    };
    assert!(compile(&schema, vec![reflexive]).is_ok());
}

#[test]
fn week12_same_as_threshold_bridge_temporal_split_and_redundancy() {
    let (mut e, p) = (Engine::default(), program(vec![]));
    let original: Vec<_> = (1..=18).map(|n| fact(1, n, 0, 0, None)).collect();
    apply(&mut e, &p, ChangeKind::Insert, original.clone());
    apply(
        &mut e,
        &p,
        ChangeKind::Insert,
        (1..7).map(|i| fact(EQ, i, i + 1, 0, None)),
    );
    assert_eq!(members(&e, 1, 0).len(), 7);
    assert!(!fused(&e, 1, 0));
    for (a, b) in [(7, 8), (8, 9)] {
        apply(&mut e, &p, ChangeKind::Insert, [fact(EQ, a, b, 0, None)]);
        assert_eq!(members(&e, 1, 0).len(), b as usize);
        assert_eq!(fused(&e, 1, 0), b > 8);
    }
    let old = e.clone();
    apply(&mut e, &p, ChangeKind::Retract, [fact(EQ, 8, 9, 0, None)]);
    assert!(!fused(&e, 1, 0));
    assert_eq!(members(&e, 1, 0).len(), 8);
    assert_eq!(members(&old, 1, 0).len(), 9);
    apply(
        &mut e,
        &p,
        ChangeKind::Insert,
        (8..18).map(|i| fact(EQ, i, i + 1, 0, None)),
    );
    apply(&mut e, &p, ChangeKind::Insert, [fact(EQ, 1, 9, 0, None)]);
    apply(&mut e, &p, ChangeKind::Retract, [fact(EQ, 1, 9, 0, None)]);
    assert_eq!(members(&e, 18, 4).len(), 18);
    apply(
        &mut e,
        &p,
        ChangeKind::Insert,
        [fact(EQ, 9, 10, 0, Some(5))],
    );
    assert_eq!(members(&e, 1, 4).len(), 18);
    assert_eq!(members(&e, 18, 5), (10..=18).map(node).collect());
    assert_eq!(members(&e, 1, 5), (1..=9).map(node).collect());
    for id in [1, 18] {
        assert!(fused(&e, id, 5));
    }
    let saved: Vec<_> = e
        .stated()
        .into_iter()
        .filter(|r| r.predicate == PredId::new(1))
        .collect();
    assert_eq!(saved.len(), original.len());
    for (actual, expected) in saved.iter().zip(&original) {
        assert_eq!(actual.handle, expected.handle);
        assert_eq!(Source::from(actual), Source::from(expected));
        assert_eq!(actual.valid, expected.valid);
    }
}

#[test]
fn week12_fused_member_replacement_retraction_and_historical_view() {
    let (mut e, p) = (Engine::default(), program(vec![]));
    apply(
        &mut e,
        &p,
        ChangeKind::Insert,
        (1..9).map(|i| fact(EQ, i, i + 1, 0, None)),
    );
    let row = fact(1, 9, 4, -7, None);
    apply(&mut e, &p, ChangeKind::Insert, [row.clone()]);
    assert!(fused(&e, 1, 10));
    let old = e.clone();
    let mut revised = row;
    revised.valid = ValidInterval::new(TimestampNs(-7), Some(TimestampNs(5))).unwrap();
    revised.handle.trust = TrustTier::ExternalUntrusted;
    apply(&mut e, &p, ChangeKind::Insert, [revised.clone()]);
    let read = |e: &Engine, at| {
        e.alias_facts(node(1), at, |_| true, &Budget::default())
            .unwrap()
    };
    assert_eq!(read(&e, 4)[0].trust, TrustTier::ExternalUntrusted);
    assert!(read(&e, 5).is_empty());
    assert_eq!(read(&old, 10)[0].trust, TrustTier::UserDirect);
    apply(&mut e, &p, ChangeKind::Retract, [revised]);
    assert!(read(&e, 4).is_empty());
}

#[test]
fn week12_same_as_authorized_alternate_paths_taint_and_hidden_member_in_both_tiers() {
    for n in [3, 9] {
        let (mut e, p) = (Engine::default(), program(vec![]));
        let mut secret_edge = fact(EQ, 1, 2, 0, None);
        secret_edge.handle.namespace = "secret".into();
        let mut secret_member = fact(2, n, 1, 0, None);
        secret_member.handle.namespace = "secret".into();
        let mut bypass = fact(EQ, 1, n, 2, Some(4));
        bypass.handle.trust = TrustTier::ExternalUntrusted;
        apply(
            &mut e,
            &p,
            ChangeKind::Insert,
            (2..n).map(|i| fact(EQ, i, i + 1, 0, None)).chain([
                secret_edge.clone(),
                bypass.clone(),
                secret_member,
                fact(1, n, 2, 0, None),
            ]),
        );
        let allowed = |r: &FactRecord| r.handle.namespace.as_ref() == "public";
        for at in [1, 4] {
            assert!(
                e.alias_facts(node(1), at, allowed, &Budget::default())
                    .unwrap()
                    .is_empty()
            );
        }
        let visible = e
            .alias_facts(node(1), 2, allowed, &Budget::default())
            .unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].path, [bypass.handle.clone()]);
        assert_eq!(visible[0].trust, TrustTier::ExternalUntrusted);
        assert_eq!(visible[0].fact.predicate, PredId::new(1));
        let candidates = e.alias_candidates(node(1), 2, &Budget::default()).unwrap();
        assert!(candidates.iter().any(|r| r.handle == secret_edge.handle));
        assert!(candidates.iter().any(|r| r.handle == bypass.handle));
    }
}

#[test]
fn week12_single_atom_constants_and_repeated_variables_require_the_actual_bridge() {
    let a = Term::Const(EncodedValue::node(node(1)));
    let b = Term::Var(3);
    let p = program(vec![
        Rule {
            id: "constant".into(),
            head: Atom {
                subject: a,
                predicate: PredId::new(3),
                object: b,
            },
            body: vec![Atom {
                subject: a,
                predicate: PredId::new(1),
                object: b,
            }],
        },
        Rule {
            id: "repeat".into(),
            head: atom(4, 0, 0),
            body: vec![atom(2, 0, 0)],
        },
    ]);
    let mut e = Engine::default();
    let mut bridge = fact(EQ, 1, 2, 5, Some(8));
    bridge.handle.namespace = "secret".into();
    apply(
        &mut e,
        &p,
        ChangeKind::Insert,
        [fact(1, 2, 3, 0, None), fact(2, 1, 2, 0, None)],
    );
    apply(&mut e, &p, ChangeKind::Insert, [bridge.clone()]);
    for (predicate, o) in [(3, 3), (4, 1)] {
        let head = Triple {
            subject: node(1),
            predicate: PredId::new(predicate),
            object: EncodedValue::node(node(o)),
        };
        assert_eq!(
            e.inferred_for(&head),
            [super::super::Span {
                start: 5,
                end: Some(8)
            }]
        );
        assert!(
            e.authorize(
                head,
                TimestampNs(6),
                |h| h.namespace.as_ref() == "public",
                &Budget::default()
            )
            .unwrap()
            .is_none()
        );
        let proof = e
            .authorize(head, TimestampNs(6), |_| true, &Budget::default())
            .unwrap()
            .unwrap();
        assert!(proof.leaves.contains(&bridge.handle));
    }
    apply(&mut e, &p, ChangeKind::Retract, [bridge]);
    assert!(e.inferred().is_empty());
}

#[test]
fn week12_same_batch_bridge_and_retracted_derived_anchor_never_ground_a_join() {
    let p = program(vec![
        Rule {
            id: "lower".into(),
            head: atom(2, 0, 1),
            body: vec![atom(1, 0, 1)],
        },
        Rule {
            id: "upper".into(),
            head: atom(4, 0, 2),
            body: vec![atom(2, 0, 1), atom(3, 1, 2)],
        },
    ]);
    let mut e = Engine::default();
    let root = fact(1, 1, 2, 0, None);
    apply(
        &mut e,
        &p,
        ChangeKind::Insert,
        [root.clone(), fact(3, 3, 4, 0, None)],
    );
    e.apply(
        &p,
        &[
            FactChange {
                kind: ChangeKind::Retract,
                fact: root,
            },
            FactChange {
                kind: ChangeKind::Insert,
                fact: fact(EQ, 2, 3, 0, None),
            },
        ],
        &Budget::default(),
    )
    .unwrap();
    assert!(e.inferred().is_empty());
}

#[test]
fn week12_cross_entity_rule_witness_requires_authorized_bridges_and_retracts() {
    let p = program(vec![Rule {
        id: "join".into(),
        head: atom(3, 0, 2),
        body: vec![atom(1, 0, 1), atom(2, 1, 2)],
    }]);
    let mut e = Engine::default();
    apply(
        &mut e,
        &p,
        ChangeKind::Insert,
        [fact(1, 1, 2, 0, None), fact(2, 4, 5, 0, None)],
    );
    let head = Triple {
        subject: node(1),
        predicate: PredId::new(3),
        object: EncodedValue::node(node(5)),
    };
    assert!(e.inferred_for(&head).is_empty());
    let mut secret = fact(EQ, 2, 4, 0, None);
    secret.handle.namespace = "secret".into();
    let a = fact(EQ, 2, 3, 1, Some(9));
    let mut b = fact(EQ, 3, 4, 3, Some(7));
    b.handle.trust = TrustTier::ExternalUntrusted;
    let bgt = Budget::default();
    apply(
        &mut e,
        &p,
        ChangeKind::Insert,
        [secret.clone(), a, b.clone()],
    );
    let public = |h: &FactHandle| h.namespace.as_ref() == "public";
    assert!(
        e.authorize(head, TimestampNs(1), public, &bgt)
            .unwrap()
            .is_none()
    );
    let proof = e
        .authorize(head, TimestampNs(4), public, &bgt)
        .unwrap()
        .unwrap();
    assert_eq!(proof.trust, TrustTier::ExternalUntrusted);
    assert_eq!(proof.leaves.len(), 4);
    apply(&mut e, &p, ChangeKind::Retract, [secret]);
    assert_eq!(
        e.inferred_for(&head),
        [super::super::Span {
            start: 3,
            end: Some(7)
        }]
    );
    apply(&mut e, &p, ChangeKind::Retract, [b]);
    assert!(e.inferred_for(&head).is_empty());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]
    #[test]
    fn week12_same_as_temporal_components_match_independent_transitive_closure(
        ops in proptest::collection::vec((1u64..12,1u64..12,0i64..3,3i64..6,any::<bool>()),8..30)) {
        let mut e=Engine::default();
        let p=program(vec![]);
        apply(&mut e,&p,ChangeKind::Insert,(1..12).map(|i|fact(1,i,i,0,None)));
        let mut edges=BTreeMap::new();
        for (s,o,start,end,insert) in ops {
            let row=fact(EQ,s,o,start,Some(end));
            if insert { edges.insert((s,o,start),end); } else { edges.remove(&(s,o,start)); }
            apply(&mut e,&p,if insert { ChangeKind::Insert } else { ChangeKind::Retract },[row]);
            for at in 0..=5 {
                let mut oracle=BTreeSet::from([s]);
                loop {
                    let size=oracle.len();
                    for (&(a,b,t0),&t1) in &edges {
                        if t0<=at && at<t1 && (oracle.contains(&a) || oracle.contains(&b)) {
                            oracle.extend([a,b]);
                        }
                    }
                    if size==oracle.len(){break;}
                }
                prop_assert_eq!(members(&e,s,at),oracle.into_iter().map(node).collect());
            }
        }
    }
}
