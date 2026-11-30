//! Drive physical writes through the scheduler plugin and read its committed
//! projection. Each seed requires a different L1 rewrite to activate the SCC.
#[path = "l1_recursive_session/memory.rs"]
mod memory;

use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_reasoner::{
    ReasoningSession,
    program::{Atom, Rule, Term},
};
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;
use std::{collections::BTreeSet, sync::Arc, time::Duration};

const TYPE: u32 = 1;
const JUNIOR: u32 = 2;
const CONTROLS: u32 = 3;
const HELD_BY: u32 = 4;
const HOLDS: u32 = 5;
const EDGE: u32 = 6;
const RISK: u32 = 7;
const TENANT: TenantId = TenantId(1);

fn entity(i: u64) -> NodeId {
    NodeId::Entity(EntityId::new(3, i).unwrap())
}
fn concept(i: u16) -> NodeId {
    NodeId::Concept(ConceptId::new(i, 3).unwrap())
}
fn ontology() -> OntologyDefinition {
    let mut d = OntologyDefinition::new(1, TYPE);
    let class_id = |n| u64::from_be_bytes(concept(n).to_be_bytes());
    for i in 1..=2 {
        d.tbox.classes.insert(class_id(i), format!("c{i}"));
    }
    d.tbox.subclass.push((class_id(1), class_id(2)));
    for p in TYPE..=RISK {
        d.tbox.predicates.insert(
            p,
            Property {
                name: format!("p{p}"),
                datatype: Datatype::Node,
                domain: None,
                range: None,
            },
        );
    }
    d.rbox.subproperty.push((JUNIOR, CONTROLS));
    d.rbox.inverses.push((HOLDS, HELD_BY));
    d
}

fn rules() -> Vec<Rule> {
    let x = Term::Var(0);
    let y = Term::Var(1);
    let class = Term::Const(EncodedValue::node(concept(2)));
    let atom = |p, s, o| Atom {
        predicate: PredId::new(p),
        subject: s,
        object: o,
    };
    let mut rules = Vec::new();
    for pattern in [
        atom(TYPE, x, class),
        atom(CONTROLS, x, y),
        atom(HELD_BY, x, y),
    ] {
        rules.push(Rule {
            id: format!("seed:{}", pattern.predicate.get()),
            head: atom(RISK, x, class),
            body: vec![pattern],
        });
    }
    rules.push(Rule {
        id: "spread".into(),
        head: atom(RISK, y, class),
        body: vec![atom(RISK, x, class), atom(EDGE, x, y)],
    });
    rules
}

fn insert(id: u64, s: NodeId, p: u32, o: NodeId, start: i64, end: i64) -> FactChange {
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(0, id).unwrap(),
                tenant: TENANT,
                namespace: "unit".into(),
                kind: FactKind::Stated,
                trust: TrustTier::UserDirect,
                policy_tags: Arc::default(),
            },
            subject: s,
            predicate: PredId::new(p),
            object: EncodedValue::node(o),
            valid: ValidInterval::new(TimestampNs(start), Some(TimestampNs(end))).unwrap(),
            confidence: Confidence::from_bits(0x3c00).unwrap(),
            props_ref: None,
        },
    }
}

async fn materialize(
    store: &LocalStorage,
    scheduler: &dyn ReasoningScheduler,
    branch: &BranchName,
    changes: Vec<FactChange>,
) -> CommitEpoch {
    let epoch = store
        .apply_batch(
            WriteBatch {
                changes: changes.clone(),
                ..Default::default()
            },
            WriteOptions {
                branch: branch.clone(),
                expected_head: None,
            },
        )
        .await
        .unwrap();
    scheduler
        .submit_delta(epoch, FactDeltaBatch { changes })
        .await
        .unwrap();
    assert_eq!(
        scheduler
            .wait_entailed(epoch, Duration::from_secs(3))
            .await
            .unwrap(),
        epoch
    );
    assert_eq!(
        store.read_manifest(branch, None).await.unwrap().commit,
        epoch
    );
    epoch
}

async fn risks(
    store: &LocalStorage,
    branch: &BranchName,
    commit: CommitEpoch,
) -> BTreeSet<(NodeId, i64, i64)> {
    store
        .inferred_facts(SnapshotView {
            branch: branch.clone(),
            commit,
            valid_at: None,
        })
        .await
        .unwrap()
        .into_iter()
        .map(|row| {
            assert_eq!(row.handle.kind, FactKind::Inferred);
            assert_eq!(row.predicate, PredId::new(RISK));
            assert_eq!(row.object, EncodedValue::node(concept(2)));
            (row.subject, row.valid.start().0, row.valid.end().unwrap().0)
        })
        .collect()
}

#[test]
fn physical_subclass_subproperty_and_inverse_changes_activate_and_retract_a_recursive_scc() {
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let branch = store.ensure_main(TENANT).unwrap();
        store.register_ontology(TENANT, &ontology()).unwrap();
        let mut next = store.read_manifest(&branch, None).await.unwrap();
        let expected_head = next.commit;
        next.commit = CommitEpoch(expected_head.0 + 1);
        next.schema = SchemaEpoch(1);
        store
            .commit_manifest(ManifestDelta {
                expected_head,
                next,
            })
            .await
            .unwrap();
        let session = ReasoningSession::open(
            store.clone(),
            store.clone(),
            branch.clone(),
            None,
            rules(),
            Default::default(),
            Default::default(),
        )
        .await
        .unwrap();
        let edges = vec![
            insert(1, entity(1), EDGE, entity(2), 5, 20),
            insert(2, entity(2), EDGE, entity(1), 6, 16),
        ];
        let empty = materialize(&store, &session, &branch, edges).await;
        assert!(risks(&store, &branch, empty).await.is_empty());
        for seed in [
            insert(3, entity(1), TYPE, concept(1), 0, 18),
            insert(4, entity(1), JUNIOR, entity(9), 0, 18),
            insert(5, entity(9), HOLDS, entity(1), 0, 18),
        ] {
            let active = materialize(&store, &session, &branch, vec![seed.clone()]).await;
            let expected = BTreeSet::from([(entity(1), 0, 18), (entity(2), 5, 18)]);
            assert_eq!(risks(&store, &branch, active).await, expected);
            let mut shorter = seed;
            shorter.fact.valid = ValidInterval::new(TimestampNs(0), Some(TimestampNs(9))).unwrap();
            let cut = materialize(&store, &session, &branch, vec![shorter.clone()]).await;
            let cut_expected = BTreeSet::from([(entity(1), 0, 9), (entity(2), 5, 9)]);
            assert_eq!(risks(&store, &branch, cut).await, cut_expected);
            shorter.kind = ChangeKind::Retract;
            let removed = materialize(&store, &session, &branch, vec![shorter]).await;
            assert!(risks(&store, &branch, removed).await.is_empty());
            assert_eq!(risks(&store, &branch, active).await, expected);
            assert_eq!(risks(&store, &branch, cut).await, cut_expected);
        }
    });
}
