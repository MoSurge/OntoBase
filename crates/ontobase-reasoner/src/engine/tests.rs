use super::*;
mod conflict_cases;
mod rdf_members;
use crate::program::{Atom, Rule, Term};
use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, HierarchyBudget, OntologyDefinition, Property};
use ontobase_traits::{
    Confidence, EncodedValue, FactHandle, FactId, NodeId, PredId, TenantId, TimestampNs, TrustTier,
    ValidInterval,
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

#[test]
fn strong_and_weak_roots_are_reversible_without_loop_carried_scores() {
    use crate::semiring::Scores;
    let program = compile(vec![
        rule("strong", atom(7, 0, 1), vec![atom(1, 0, 1)]),
        rule("weak", atom(7, 0, 1), vec![atom(3, 0, 1)]),
        rule("turn", atom(8, 0, 1), vec![atom(7, 0, 1)]),
        rule("return", atom(7, 0, 1), vec![atom(8, 0, 1)]),
    ]);
    let mut strong = record(10, 1, 2, 3, 0, None);
    let mut weak = record(11, 3, 2, 3, 0, None);
    strong.confidence = Confidence::from_bits(0x3b00).unwrap();
    weak.confidence = Confidence::from_bits(0x3800).unwrap();
    let budget = Budget::default();
    let mut engine = Engine::default();
    let t = TimestampNs(4);
    let key = Triple {
        subject: strong.subject,
        predicate: PredId::new(7),
        object: strong.object,
    };
    let other = Triple {
        predicate: PredId::new(8),
        ..key
    };
    let best = Scores::from_confidence(strong.confidence);
    let fallback = Scores::from_confidence(weak.confidence);
    engine
        .apply(
            &program,
            &[plus(strong.clone()), plus(weak.clone())],
            &budget,
        )
        .unwrap();
    let original_counts = engine.support_counts(key, t).unwrap().clone();
    assert_eq!(original_counts.policies.values().sum::<u64>(), 3);
    assert_eq!(original_counts.scores[&best], 2); // external root and one direct recursive witness
    assert_eq!(original_counts.scores[&fallback], 1);
    for k in [key, other] {
        assert_eq!(engine.materialized_scores(k, t), Some(best.clone()));
    }

    let mut lowered = strong.clone();
    lowered.confidence = Confidence::from_bits(0x3000).unwrap();
    lowered.handle.policy_tags = Arc::new(["private".into()].into());
    let delta = engine
        .apply(&program, &[plus(lowered.clone())], &budget)
        .unwrap();
    assert!(delta.touched.is_empty()); // same Boolean closure
    assert_eq!(delta.annotation_keys, BTreeSet::from([key, other]));
    for k in [key, other] {
        assert_eq!(engine.materialized_scores(k, t), Some(fallback.clone()));
    }
    let restricted = vec![PolicyFactor::Leaf {
        namespace: lowered.handle.namespace.clone(),
        tags: lowered.handle.policy_tags.clone(),
    }];
    assert_eq!(
        engine.support_counts(key, t).unwrap().policies[&restricted],
        1
    );

    engine
        .apply(&program, &[plus(strong.clone())], &budget)
        .unwrap();
    assert_eq!(engine.support_counts(key, t), Some(&original_counts));
    engine
        .apply(&program, &[minus(strong.clone())], &budget)
        .unwrap();
    for k in [key, other] {
        assert_eq!(engine.materialized_scores(k, t), Some(fallback.clone()));
    }
    engine.apply(&program, &[minus(weak)], &budget).unwrap();
    assert!(
        engine.support_counts(key, t).is_none() && engine.materialized_scores(other, t).is_none()
    );
}

#[test]
fn a_and_a_times_b_are_distinct_counted_monomials() {
    let p = compile(vec![
        rule("a", atom(8, 0, 1), vec![atom(1, 0, 1)]),
        rule("another-a", atom(8, 0, 1), vec![atom(3, 0, 1)]),
        rule("a*b", atom(8, 0, 1), vec![atom(1, 0, 1), atom(4, 0, 1)]),
    ]);
    let mut a = record(1, 1, 2, 3, 0, None);
    a.handle.policy_tags = Arc::new(["a".into()].into());
    let mut duplicate = record(2, 3, 2, 3, 0, None);
    duplicate.handle.policy_tags = a.handle.policy_tags.clone();
    let mut b = record(3, 4, 2, 3, 0, None);
    b.handle.policy_tags = Arc::new(["b".into()].into());
    let k = Triple {
        subject: a.subject,
        predicate: PredId::new(8),
        object: a.object,
    };
    let term = |f: &FactRecord| PolicyFactor::Leaf {
        namespace: f.handle.namespace.clone(),
        tags: f.handle.policy_tags.clone(),
    };
    let fa = term(&a);
    let ab = vec![fa.clone(), term(&b)];
    let mut e = Engine::default();
    let t = TimestampNs(1);
    let budget = Budget::default();
    e.apply(
        &p,
        &[plus(a.clone()), plus(duplicate.clone()), plus(b.clone())],
        &budget,
    )
    .unwrap();
    let bag = e.support_counts(k, t).unwrap();
    assert_eq!(bag.policies[&vec![fa.clone()]], 2);
    assert_eq!(bag.policies[&ab], 1);
    assert_eq!(bag.scores.values().sum::<u64>(), 3);
    e.apply(&p, &[minus(duplicate), minus(b)], &budget).unwrap();
    assert_eq!(
        e.support_counts(k, t).unwrap().policies,
        [(vec![fa], 1)].into()
    );
}

#[test]
fn rule_factors_keep_identity_program_compatible_and_cost_independent_of_confidence() {
    use crate::semiring::Dyadic;
    let base = || compile(vec![rule("apply", atom(7, 0, 1), vec![atom(1, 0, 1)])]);
    let original = base().fingerprint();
    let weighted = RuleWeight {
        confidence: Confidence::from_bits(0x3800).unwrap(),
        cost: 7,
    };
    let p = base()
        .with_rule_weights([("apply".into(), weighted)].into())
        .unwrap();
    assert_ne!(p.fingerprint(), original);
    assert!(
        base()
            .with_rule_weights([("missing".into(), RuleWeight::default())].into())
            .is_err()
    );
    let row = record(1, 1, 2, 3, 0, None);
    let key = Triple {
        subject: row.subject,
        predicate: PredId::new(7),
        object: row.object,
    };
    let mut engine = Engine::default();
    engine.apply(&p, &[plus(row)], &Budget::default()).unwrap();
    let scores = engine.materialized_scores(key, TimestampNs(0)).unwrap();
    assert_eq!(scores.viterbi, Dyadic::from_confidence(weighted.confidence));
    assert_eq!(scores.godel, scores.viterbi);
    assert_eq!(scores.tropical, Dyadic::from_u64(7));
    let default = p
        .with_rule_weights([("apply".into(), RuleWeight::default())].into())
        .unwrap();
    assert_eq!(default.fingerprint(), original);
    assert!(engine.apply(&default, &[], &Budget::default()).is_err());
}
