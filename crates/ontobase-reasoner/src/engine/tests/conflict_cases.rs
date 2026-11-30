use super::*;
use crate::{
    engine::conflicts::{ConflictKind, ConflictPolicy},
    semiring::Dyadic,
};
use ontobase_traits::ConceptId;
use proptest::prelude::*;

fn configured(def: OntologyDefinition, rules: Vec<Rule>) -> Program {
    let h = HierarchyBudget::default();
    Program::compile(&def.compile(h).unwrap(), rules, h).unwrap()
}

fn alias_rule(id: &str, source: u32, target: u32) -> Rule {
    rule(id, atom(target, 0, 1), vec![atom(source, 0, 1)])
}

#[test]
fn conflict_quarantine_restores_exact_bags_after_shorten_and_retract() {
    let mut def = ontology();
    def.rbox.functional.insert(1);
    let p = configured(
        def,
        vec![
            alias_rule("subproperty", 1, 6),
            alias_rule("independent", 3, 6),
            alias_rule("cycle", 6, 6),
        ],
    );
    let a = record(1, 2, 1, 2, 0, Some(20));
    let mut b = record(2, 1, 1, 3, 5, Some(15));
    b.handle.namespace = "hidden".into();
    let mut independent = record(3, 3, 1, 2, 0, Some(20));
    independent.confidence = Confidence::from_bits(0x3800).unwrap();
    let unrelated = record(4, 3, 9, 7, 6, Some(12));
    let outcome = Source::from(&record(10, 6, 1, 2, 0, None)).triple;
    let local = Source::from(&record(11, 6, 9, 7, 0, None)).triple;
    let at = TimestampNs(10);
    let budget = Budget::default();
    let mut e = Engine::default();
    e.apply(
        &p,
        &[plus(a.clone()), plus(independent), plus(unrelated)],
        &budget,
    )
    .unwrap();
    let baseline = e.support_counts(outcome, at).unwrap().clone();
    e.apply(&p, &[plus(b.clone())], &budget).unwrap();
    let historical = e.clone();
    let intervals = |point| {
        e.unquarantined_intervals(&a, point, &mut Work::new(&budget))
            .unwrap()
            .into_iter()
            .map(Span::from)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        intervals(None),
        [
            Span {
                start: 0,
                end: Some(5)
            },
            Span {
                start: 15,
                end: Some(20)
            }
        ]
    );
    assert!(intervals(Some(at)).is_empty());
    assert_eq!(
        intervals(Some(TimestampNs(18))),
        [Span {
            start: 15,
            end: Some(20)
        }]
    );
    assert_eq!(
        e.inferred_for(&outcome),
        [Span {
            start: 0,
            end: Some(20)
        }]
    );
    assert_eq!(
        e.materialized_scores(outcome, at).unwrap().viterbi,
        Dyadic::from_parts(1, 1).unwrap()
    );
    assert_ne!(e.support_counts(outcome, at).unwrap(), &baseline);
    assert_eq!(
        e.materialized_scores(local, at).unwrap().viterbi,
        Dyadic::one()
    );
    for (t, lo, hi) in [(2, 0, 5), (17, 15, 20)] {
        let detail = e
            .explain_authorized(
                outcome,
                TimestampNs(t),
                |_| true,
                &Default::default(),
                &budget,
            )
            .unwrap()
            .unwrap();
        let justified = detail
            .proofs
            .iter()
            .find(|p| p.tree.rule.as_ref() == "subproperty")
            .unwrap();
        assert_eq!(
            Span::from(justified.tree.valid),
            Span {
                start: lo,
                end: Some(hi)
            }
        );
    }
    assert_eq!(
        e.authorize(outcome, at, |_| true, &budget)
            .unwrap()
            .unwrap()
            .leaves
            .len(),
        1
    );
    let diagnostics = e.conflicts(&p, at, |_| true, &budget).unwrap();
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(
        diagnostics[0].valid,
        Span {
            start: 5,
            end: Some(15)
        }
    );
    assert_eq!(diagnostics[0].quarantined, [true, true]);
    assert!(
        e.conflicts(&p, at, |r| r.handle.namespace.as_ref() != "hidden", &budget)
            .unwrap()
            .is_empty()
    );
    assert_eq!(e.conflict_candidates(&p, at, &budget).unwrap().len(), 4);
    b.valid = ValidInterval::new(TimestampNs(5), Some(TimestampNs(9))).unwrap();
    e.apply(&p, &[plus(b.clone())], &budget).unwrap();
    assert_eq!(e.support_counts(outcome, at).unwrap(), &baseline);
    assert!(e.conflicts(&p, at, |_| true, &budget).unwrap().is_empty());
    assert_eq!(
        historical.conflicts(&p, at, |_| true, &budget).unwrap(),
        diagnostics
    );
    e.apply(&p, &[minus(b)], &budget).unwrap();
    assert_eq!(
        e.support_counts(outcome, TimestampNs(7)).unwrap(),
        &baseline
    );
    assert!(
        e.stated()
            .iter()
            .any(|r| r.handle == a.handle && r.valid == a.valid)
    );
}

#[test]
fn conflict_disjoint_l1_and_derived_claim_suppresses_only_its_witness() {
    let mut def = ontology();
    let [child, a, b] = [1, 2, 3].map(|i| ConceptId::new(1, i).unwrap());
    let [child_id, a_id, b_id] = [child, a, b].map(|c| u64::from_be_bytes(c.to_be_bytes()));
    def.tbox.classes = BTreeMap::from([
        (child_id, "child".into()),
        (a_id, "a".into()),
        (b_id, "b".into()),
    ]);
    def.tbox.subclass.push((child_id, a_id));
    def.tbox.disjoint_classes.push((a_id, b_id));
    let mut ty = atom(99, 0, 1);
    ty.object = Term::Const(EncodedValue::node(NodeId::Concept(b)));
    let p = configured(
        def,
        vec![
            rule("derive-B", ty, vec![atom(4, 0, 1)]),
            alias_rule("unrelated", 4, 6),
        ],
    );
    let mut child_row = record(1, 99, 1, 1, 0, None);
    child_row.object = EncodedValue::node(NodeId::Concept(child));
    let witness = record(2, 4, 1, 3, 3, Some(8));
    let key = Triple {
        subject: node(1),
        predicate: PredId::new(99),
        object: EncodedValue::node(NodeId::Concept(b)),
    };
    let independent = Source::from(&record(9, 6, 1, 3, 0, None)).triple;
    let budget = Budget::default();
    let mut e = Engine::default();
    e.apply(
        &p,
        &[plus(child_row.clone()), plus(witness.clone())],
        &budget,
    )
    .unwrap();
    let conflict = e
        .conflicts(&p, TimestampNs(4), |_| true, &budget)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(conflict.kind, ConflictKind::DisjointClasses);
    assert_eq!(conflict.left_evidence, [child_row.handle.id]);
    assert_eq!(conflict.right_evidence, [witness.handle.id]);
    assert!(e.inferred_for(&key).is_empty());
    assert!(e.source_quarantined(&child_row, TimestampNs(3)));
    assert!(!e.source_quarantined(&witness, TimestampNs(3)));
    assert_eq!(
        e.inferred_for(&independent),
        [Span {
            start: 3,
            end: Some(8)
        }]
    );
    e.apply(&p, &[minus(child_row)], &budget).unwrap();
    assert_eq!(
        e.inferred_for(&key),
        [Span {
            start: 3,
            end: Some(8)
        }]
    );
}

#[test]
fn conflict_functional_temporal_same_as_and_namespace_preference_ties() {
    let budget = Budget::default();
    for policy in [
        ConflictPolicy::PreferLatestValid,
        ConflictPolicy::PreferHigherConfidence,
    ] {
        let mut def = ontology();
        def.rbox.same_as = Some(8);
        def.rbox.functional.insert(1);
        let p = configured(def, vec![alias_rule("use", 1, 6)])
            .with_conflict_policies(BTreeMap::from([("N".into(), policy)]));
        let mut weaker = record(1, 1, 1, 2, 0, Some(20));
        weaker.confidence = Confidence::from_bits(0x3800).unwrap();
        let mut stronger = record(2, 1, 1, 3, 3, Some(15));
        let equality = record(3, 8, 2, 3, 5, Some(10));
        let mut e = Engine::default();
        e.apply(
            &p,
            &[
                plus(weaker.clone()),
                plus(stronger.clone()),
                plus(equality.clone()),
            ],
            &budget,
        )
        .unwrap();
        let records = e.conflicts(&p, TimestampNs(3), |_| true, &budget).unwrap();
        assert_eq!(records[0].policy, policy);
        assert_eq!(records[0].quarantined, [true, false]);
        assert_eq!(
            records[0].valid,
            Span {
                start: 3,
                end: Some(5)
            }
        );
        assert!(
            e.conflicts(&p, TimestampNs(8), |_| true, &budget)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            e.conflicts(&p, TimestampNs(10), |_| true, &budget).unwrap()[0].valid,
            Span {
                start: 10,
                end: Some(15)
            }
        );
        e.apply(&p, &[minus(equality), minus(stronger.clone())], &budget)
            .unwrap();
        stronger.valid = ValidInterval::new(TimestampNs(0), Some(TimestampNs(20))).unwrap();
        stronger.confidence = weaker.confidence;
        e.apply(&p, &[plus(stronger)], &budget).unwrap();
        assert_eq!(
            e.conflicts(&p, TimestampNs(8), |_| true, &budget).unwrap()[0].quarantined,
            [true, true]
        );
        assert!(e.inferred().is_empty());
    }
}

#[test]
fn conflict_diagnostics_hidden_same_as_is_observationally_invisible() {
    let mut def = ontology();
    def.rbox.same_as = Some(8);
    def.rbox.functional.insert(1);
    let p = configured(def, vec![]);
    let budget = Budget::default();
    let mut e = Engine::default();
    let left = record(1, 1, 1, 2, 0, None);
    let right = record(2, 1, 1, 3, 3, Some(20));
    let mut hidden = record(3, 8, 2, 3, 5, Some(10));
    hidden.handle.namespace = "private".into();
    e.apply(&p, &[plus(left), plus(right)], &budget).unwrap();
    let public = |row: &FactRecord| row.handle.namespace.as_ref() != "private";
    let expected = e.conflicts(&p, TimestampNs(8), public, &budget).unwrap();
    assert_eq!(
        expected[0].valid,
        Span {
            start: 3,
            end: Some(20)
        }
    );
    e.apply(&p, &[plus(hidden)], &budget).unwrap();
    for t in [3, 8, 10] {
        assert_eq!(
            e.conflicts(&p, TimestampNs(t), public, &budget).unwrap(),
            expected
        );
    }
    assert!(
        e.conflicts(&p, TimestampNs(8), |_| true, &budget)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn conflict_aliased_subjects_require_the_connecting_path_in_diagnostics() {
    let mut def = ontology();
    def.rbox.same_as = Some(8);
    def.rbox.functional.insert(1);
    let p = configured(def, vec![]);
    let budget = Budget::default();
    let left = record(1, 1, 1, 4, 0, None);
    let right = record(2, 1, 2, 5, 0, None);
    let mut link = record(3, 8, 1, 2, 3, Some(9));
    link.handle.namespace = "private".into();
    let mut e = Engine::default();
    e.apply(
        &p,
        &[plus(left), plus(right.clone()), plus(link.clone())],
        &budget,
    )
    .unwrap();
    let at = TimestampNs(4);
    assert!(
        e.conflicts(
            &p,
            at,
            |r| r.handle.namespace.as_ref() != "private",
            &budget
        )
        .unwrap()
        .is_empty()
    );
    let diagnostics = e.conflicts(&p, at, |_| true, &budget).unwrap();
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(
        diagnostics[0].valid,
        Span {
            start: 3,
            end: Some(9)
        }
    );
    assert!(diagnostics[0].right_evidence.contains(&link.handle.id));
    assert!(e.source_quarantined(&right, at));
    assert!(!e.source_quarantined(&link, at));
}

#[test]
fn conflict_confidence_diagnostics_compare_only_authorized_groundings() {
    let mut def = ontology();
    def.rbox.subproperty.clear();
    def.rbox.functional.insert(1);
    let p = configured(
        def,
        vec![
            alias_rule("public", 3, 6),
            alias_rule("secret", 4, 6),
            alias_rule("claim", 6, 1),
        ],
    )
    .with_conflict_policies(BTreeMap::from([
        ("N".into(), ConflictPolicy::PreferHigherConfidence),
        ("private".into(), ConflictPolicy::PreferHigherConfidence),
    ]));
    let budget = Budget::default();
    let mut low = record(1, 3, 1, 2, 0, None);
    low.confidence = Confidence::from_bits(0x3800).unwrap();
    let mut medium = record(2, 1, 1, 4, 0, None);
    medium.confidence = Confidence::from_bits(0x3900).unwrap();
    let mut secret = record(3, 4, 1, 2, 0, None);
    secret.handle.namespace = "private".into();
    let at = TimestampNs(3);
    let public = |r: &FactRecord| r.handle.namespace.as_ref() != "private";
    let mut e = Engine::default();
    e.apply(&p, &[plus(low), plus(medium)], &budget).unwrap();
    let expected = e.conflicts(&p, at, public, &budget).unwrap();
    assert_eq!(expected[0].quarantined, [true, false]);
    e.apply(&p, &[plus(secret)], &budget).unwrap();
    assert_eq!(e.conflicts(&p, at, public, &budget).unwrap(), expected);
    assert_eq!(
        e.conflicts(&p, at, |_| true, &budget).unwrap()[0].quarantined,
        [false, true]
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(36))]
    #[test]
    fn conflict_cyclic_alternatives_match_independent_temporal_oracle(
        operations in prop::collection::vec((0usize..4,0u8..4,1i64..7),8..32)
    ) {
        let mut def=ontology();
        def.rbox.functional.insert(1);
        let p=configured(def,vec![
            alias_rule("functional",1,6), alias_rule("independent",3,6),
            alias_rule("go",6,7), alias_rule("return",7,6)
        ]);
        let mut rows=[record(1,1,1,3,0,None),record(2,1,1,4,1,None),
            record(3,3,1,3,0,None),record(4,3,1,4,0,None)];
        let mut present=[false;4];
        let mut e=Engine::default();
        let b=Budget::default();
        for (index,operation,length) in operations {
            let r=&mut rows[index];
            let start=r.valid.start();
            r.valid=ValidInterval::new(start,Some(TimestampNs(start.0+length))).unwrap();
            r.confidence=Confidence::from_bits(if operation==1 {0x3800} else {0x3c00}).unwrap();
            present[index]=operation!=0;
            let change=if present[index]{plus(r.clone())}else{minus(r.clone())};
            e.apply(&p,&[change],&b).unwrap();
            for t in 0..8 {
                let alive=[0,1,2,3].map(|i| present[i] && rows[i].valid.start().0 <= t && t < rows[i].valid.end().unwrap().0);
                let conflict=alive[0] && alive[1];
                prop_assert_eq!(!e.conflicts(&p,TimestampNs(t),|_|true,&b).unwrap().is_empty(),conflict);
                for target in [0,1] {
                    let score=(0..4).filter(|&i| i%2==target && alive[i] && (i>=2 || !conflict))
                        .map(|i| Dyadic::from_confidence(rows[i].confidence)).max();
                    for predicate in [6,7] {
                        let key=Source::from(&record(12,predicate,1,3+target as u64,0,None)).triple;
                        prop_assert_eq!(e.materialized_scores(key,TimestampNs(t)).map(|s|s.viterbi),score.clone());
                    }
                }
            }
        }
    }
}
