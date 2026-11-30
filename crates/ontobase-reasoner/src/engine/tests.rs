use super::*;
use crate::program::{Atom, Rule, Term};
use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, HierarchyBudget, OntologyDefinition, Property};
use ontobase_traits::{
    Confidence, EncodedValue, FactHandle, FactId, NodeId, PredId, TenantId, TimestampNs, TrustTier,
};

fn ontology() -> OntologyDefinition {
    let mut def = OntologyDefinition::new(1, 99);
    for p in 1..=8 {
        def.tbox.predicates.insert(
            p,
            Property {
                name: format!("p{p}"),
                datatype: Datatype::Node,
                domain: None,
                range: None,
            },
        );
    }
    def.rbox.subproperty.push((2, 1));
    def
}
fn atom(p: u32, a: u8, b: u8) -> Atom {
    Atom {
        predicate: PredId::new(p),
        subject: Term::Var(a),
        object: Term::Var(b),
    }
}
fn rule(id: &str, head: Atom, body: Vec<Atom>) -> Rule {
    Rule {
        id: id.into(),
        head,
        body,
    }
}
fn node(n: u64) -> NodeId {
    NodeId::Entity(EntityId::new(1, n).unwrap())
}
fn record(id: u64, p: u32, s: u64, o: u64, start: i64, end: Option<i64>) -> FactRecord {
    FactRecord {
        handle: FactHandle {
            id: FactId::new(1, id).unwrap(),
            tenant: TenantId(1),
            kind: FactKind::Stated,
            namespace: "N".into(),
            trust: TrustTier::UserDirect,
            policy_tags: Default::default(),
        },
        subject: node(s),
        predicate: PredId::new(p),
        object: EncodedValue::node(node(o)),
        valid: ValidInterval::new(TimestampNs(start), end.map(TimestampNs)).unwrap(),
        confidence: Confidence::from_bits(0x3c00).unwrap(),
        props_ref: None,
    }
}
fn plus(fact: FactRecord) -> FactChange {
    FactChange {
        kind: ChangeKind::Insert,
        fact,
    }
}
fn minus(fact: FactRecord) -> FactChange {
    FactChange {
        kind: ChangeKind::Retract,
        fact,
    }
}
fn compile(rules: Vec<Rule>) -> Program {
    let budget = HierarchyBudget::default();
    Program::compile(&ontology().compile(budget).unwrap(), rules, budget).unwrap()
}

#[test]
fn ql_alone_never_allocates_materialized_alias_rows() {
    let mut engine = Engine::default();
    let program = compile(vec![]);
    let stats = engine
        .apply(
            &program,
            &[plus(record(1, 2, 1, 2, -10, None))],
            &Budget::default(),
        )
        .unwrap();
    assert_eq!(stats.derived, 0);
    assert_eq!(engine.stated().len(), 1);
    assert!(engine.slices.is_empty() && stats.touched.is_empty());
}

#[test]
fn exact_temporal_witnesses_survive_metadata_replacement_without_absorption() {
    let rules = vec![
        rule("p", atom(6, 0, 1), vec![atom(1, 0, 1)]),
        rule("q", atom(6, 0, 1), vec![atom(3, 0, 1)]),
        rule("loop", atom(6, 1, 0), vec![atom(6, 0, 1)]),
    ];
    let program = compile(rules);
    let mut e = Engine::default();
    let b = Budget::default();
    let mut a = record(1, 2, 1, 2, 1, Some(9)); // Subproperty triggers 'p'.
    a.handle.namespace = "finance".into();
    a.handle.policy_tags = Arc::new(BTreeSet::from(["inside".into()]));
    let mut c = record(2, 3, 1, 2, 4, Some(12));
    c.handle.namespace = "partner".into();
    c.handle.trust = TrustTier::ExternalUntrusted;
    let key = Triple {
        subject: node(1),
        predicate: PredId::new(6),
        object: EncodedValue::node(node(2)),
    };
    let same_key_stated = record(3, 6, 1, 2, 20, Some(22));
    e.apply(
        &program,
        &[plus(a.clone()), plus(c.clone()), plus(same_key_stated)],
        &b,
    )
    .unwrap();
    let allow = |h: &FactHandle| h.namespace.as_ref() == "partner";
    let proof = e
        .authorize(key, TimestampNs(5), allow, &b)
        .unwrap()
        .unwrap();
    assert_eq!(proof.trust, TrustTier::ExternalUntrusted);
    assert_eq!(proof.leaves, [c.handle.clone()]);
    assert!(
        e.authorize(key, TimestampNs(2), allow, &b)
            .unwrap()
            .is_none()
    );
    assert_eq!(e.leaf_handles(key, TimestampNs(5), &b).unwrap().len(), 2);
    let mut corrected = c.clone();
    corrected.valid = ValidInterval::new(TimestampNs(4), Some(TimestampNs(7))).unwrap();
    corrected.handle.policy_tags = Arc::new(BTreeSet::from(["private".into()]));
    e.apply(&program, &[plus(corrected)], &b).unwrap();
    assert!(
        e.authorize(
            key,
            TimestampNs(6),
            |h| allow(h) && h.policy_tags.is_empty(),
            &b
        )
        .unwrap()
        .is_none()
    );
    assert!(
        e.authorize(key, TimestampNs(8), allow, &b)
            .unwrap()
            .is_none()
    );
    e.apply(&program, &[minus(a)], &b).unwrap();
    assert_eq!(
        e.inferred_for(&key),
        [
            Span {
                start: 4,
                end: Some(7)
            },
            Span {
                start: 20,
                end: Some(22)
            }
        ]
    );
}

#[test]
fn disconnected_work_is_independent_of_unrelated_rule_component() {
    let p = compile(vec![
        rule("local", atom(7, 0, 1), vec![atom(1, 0, 1)]),
        rule("other", atom(8, 0, 1), vec![atom(3, 0, 1)]),
    ]);
    let b = Budget::default();
    let mut e = Engine::default();
    let initial = plus(record(77, 2, 0, 1, -1, None));
    e.apply(&p, std::slice::from_ref(&initial), &b).unwrap();
    let mut larger = e.clone();
    let other = (0..500)
        .map(|i| plus(record(i + 800, 3, 10 + i, 11 + i, -1, None)))
        .collect::<Vec<_>>();
    larger.apply(&p, &other, &b).unwrap();
    let cut = [minus(initial.fact)];
    let local = e.apply(&p, &cut, &b).unwrap();
    let extra = larger.apply(&p, &cut, &b).unwrap();
    assert_eq!(
        (extra.candidates, extra.derived, extra.touched),
        (local.candidates, local.derived, local.touched)
    );
}

#[test]
fn acyclic_join_counts_simultaneous_deltas_and_alternate_intermediates() {
    let p = compile(vec![rule(
        "chain",
        atom(8, 0, 2),
        vec![atom(1, 0, 1), atom(3, 1, 2)],
    )]);
    let mut e = Engine::default();
    let b = Budget::default();
    let a = record(1, 1, 10, 11, 0, None);
    let c = record(2, 3, 11, 14, 0, None);
    let x = record(3, 1, 10, 12, 0, None);
    let y = record(4, 3, 12, 14, 0, None);
    let target = Triple {
        subject: node(10),
        predicate: PredId::new(8),
        object: EncodedValue::node(node(14)),
    };
    let batch = [
        plus(a.clone()),
        plus(c.clone()),
        plus(x.clone()),
        plus(y.clone()),
    ];
    e.apply(&p, &batch, &b).unwrap();
    assert_eq!(e.slice_at(TimestampNs(0)).unwrap().weight(&target), Some(2));
    let stats = e.apply(&p, &[minus(a), minus(c)], &b).unwrap();
    assert!(stats.touched.is_empty());
    assert_eq!(e.slice_at(TimestampNs(0)).unwrap().weight(&target), Some(1));
    let stats = e.apply(&p, &[minus(x), minus(y)], &b).unwrap();
    assert_eq!(stats.touched, BTreeSet::from([target]));
    assert!(e.inferred_for(&target).is_empty());
}
