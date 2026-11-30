//! Exercise the public EXPLAIN boundary with a real derived chain and a
//! standard-size worker stack, including the exact probability of every leaf.
use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_reasoner::{
    engine::{Budget, Engine, EngineError},
    explain::{Evidence, ExplainOptions, ProbabilityScope},
    program::{Atom, Program, Rule, Term, Triple},
    semiring::Dyadic,
};
use ontobase_traits::*;

const FIRST_LEAF: u32 = 10;
const FIRST_HEAD: u32 = 200;

fn chain(depth: u32) -> (Engine, Triple) {
    let mut definition = OntologyDefinition::new(1, 1);
    let mut rules = Vec::new();
    let mut changes = Vec::new();
    let subject = NodeId::Entity(EntityId::new(0, 1).unwrap());
    let object = EncodedValue::node(NodeId::Entity(EntityId::new(0, 2).unwrap()));
    let atom = |predicate| Atom {
        predicate: PredId::new(predicate),
        subject: Term::Var(0),
        object: Term::Var(1),
    };
    for i in 0..depth {
        let leaf = FIRST_LEAF + i;
        let head = FIRST_HEAD + i;
        for p in [leaf, head] {
            definition.tbox.predicates.insert(
                p,
                Property {
                    name: format!("p{p}"),
                    datatype: Datatype::Node,
                    domain: None,
                    range: None,
                },
            );
        }
        let mut body = vec![atom(leaf)];
        if i > 0 {
            body.push(atom(head - 1));
        }
        rules.push(Rule {
            id: format!("chain-{i}"),
            head: atom(head),
            body,
        });
        changes.push(FactChange {
            kind: ChangeKind::Insert,
            fact: FactRecord {
                handle: FactHandle {
                    id: FactId::new(0, u64::from(i)).unwrap(),
                    tenant: TenantId(1),
                    namespace: "public".into(),
                    kind: FactKind::Stated,
                    trust: TrustTier::UserDirect,
                    policy_tags: Default::default(),
                },
                subject,
                object,
                predicate: PredId::new(leaf),
                valid: ValidInterval::new(TimestampNs(0), None).unwrap(),
                confidence: Confidence::from_bits(1).unwrap(),
                props_ref: None,
            },
        });
    }
    let schema = definition.compile(Default::default()).unwrap();
    let program = Program::compile(&schema, rules, Default::default()).unwrap();
    let mut engine = Engine::default();
    engine
        .apply(
            &program,
            &changes,
            &Budget {
                max_depth: 256,
                ..Default::default()
            },
        )
        .unwrap();
    (
        engine,
        Triple {
            subject,
            object,
            predicate: PredId::new(FIRST_HEAD + depth - 1),
        },
    )
}

#[test]
fn public_explain_exactly_handles_depth_128_and_rejects_129_on_a_two_mib_stack() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let (engine, deep) = chain(129);
            let target = Triple {
                predicate: PredId::new(FIRST_HEAD + 127),
                ..deep
            };
            let options = ExplainOptions {
                exact_probability: true,
                ..Default::default()
            };
            let result = engine
                .explain_authorized(
                    target,
                    TimestampNs(0),
                    |_| true,
                    &options,
                    &Budget::default(),
                )
                .unwrap()
                .unwrap();
            let expected = Dyadic::from_parts(1, 128 * 24).unwrap();
            assert_eq!(result.scores.viterbi, expected);
            assert_eq!(result.proofs.len(), 1);
            assert_eq!(result.proofs[0].leaves.len(), 128);
            assert!(result.complete);
            let probability = result.probability.unwrap();
            assert_eq!(probability.scope, ProbabilityScope::AllAuthorized);
            assert_eq!(probability.value, expected);
            let mut path = &*result.proofs[0].tree;
            let mut depth = 1;
            while let Some(child) = path.premises.iter().find_map(|p| match p {
                Evidence::Inferred(n) => Some(n.as_ref()),
                Evidence::Stated(_) => None,
            }) {
                path = child;
                depth += 1;
            }
            assert_eq!(depth, 128);
            let permissive = Budget {
                max_depth: 4096,
                ..Default::default()
            };
            assert!(matches!(
                engine.explain_authorized(deep, TimestampNs(0), |_| true, &options, &permissive),
                Err(EngineError::Budget {
                    resource: "proof depth",
                    used: 129,
                    limit: 128,
                    ..
                })
            ));
        })
        .unwrap()
        .join()
        .unwrap();
}
