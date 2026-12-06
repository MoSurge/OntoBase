//! Diagnostic of v0.2 native slot semantics at the RDF import boundary.
//! The final assertion is the approved RDF membership contract.
use std::{future::poll_fn, ops::Bound};

use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, HierarchyBudget, OntologyDefinition, Property};
use ontobase_reasoner::{
    engine::{Budget, Engine},
    program::{Atom, Program, Rule, Term, Triple},
};
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;

fn assertion(lexical: &str, id: u64, namespace: &str, bits: u16) -> FactRecord {
    FactRecord {
        handle: FactHandle {
            id: FactId::new(1, id).unwrap(),
            tenant: TenantId(1),
            kind: FactKind::Stated,
            namespace: namespace.into(),
            trust: TrustTier::ExternalUntrusted,
            policy_tags: Default::default(),
        },
        subject: NodeId::Entity(EntityId::new(1, 1).unwrap()),
        predicate: PredId::new(1),
        object: EncodedValue::int64(lexical.parse().unwrap()),
        valid: ValidInterval::new(TimestampNs(0), Some(TimestampNs(10))).unwrap(),
        confidence: Confidence::from_bits(bits).unwrap(),
        props_ref: None,
    }
}

async fn read_ids(store: &LocalStorage, branch: &BranchName, epoch: CommitEpoch) -> Vec<u64> {
    let mut stream = store.scan_spo(
        SpoRange { start: Bound::Unbounded, end: Bound::Unbounded },
        SnapshotView { branch: branch.clone(), commit: epoch, valid_at: Some(TimestampNs(3)) },
    ).await.unwrap();
    let mut ids = Vec::new();
    while let Some(row) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        ids.push(row.unwrap().fact.handle.id.sequence());
    }
    ids.sort_unstable();
    ids
}

#[test]
fn independent_rdf_members_at_same_native_slot() {
    let a = assertion("01", 11, "public", 0x3800);
    let b = assertion("1", 12, "private", 0x3c00);
    assert_eq!(a.object, b.object);
    let inserts: Vec<_> = [a.clone(), b.clone()].into_iter().map(|fact| FactChange {
        kind: ChangeKind::Insert, fact,
    }).collect();
    let retract = FactChange { kind: ChangeKind::Retract, fact: b };
    let (at_insert, after_retract, old_after_reopen) = block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let open = || LocalStorage::open(dir.path(), [a.predicate]).unwrap();
        let store = open();
        let branch = store.ensure_main(TenantId(1)).unwrap();
        let opts = |expected_head| WriteOptions { branch: branch.clone(), expected_head };
        let batch = |changes| WriteBatch { changes, ..Default::default() };
        let first = store.apply_batch(batch(inserts.clone()), opts(Some(CommitEpoch(0)))).await.unwrap();
        let at_insert = read_ids(&store, &branch, first).await;
        let second = store.apply_batch(batch(vec![retract.clone()]), opts(Some(first))).await.unwrap();
        drop(store);
        let restored = open();
        (at_insert, read_ids(&restored, &branch, second).await, read_ids(&restored, &branch, first).await)
    });
    let mut definition = OntologyDefinition::new(1, 99);
    for p in [1, 2] {
        definition.tbox.predicates.insert(p, Property {
            name: format!("p{p}"), datatype: Datatype::Int64, domain: None, range: None,
        });
    }
    let atom = |p| Atom { subject: Term::Var(0), predicate: PredId::new(p), object: Term::Var(1) };
    let hierarchy = HierarchyBudget::default();
    let program = Program::compile(&definition.compile(hierarchy).unwrap(), vec![Rule {
        id: "derive".into(), head: atom(2), body: vec![atom(1)],
    }], hierarchy).unwrap();
    let derived = Triple { subject: a.subject, predicate: PredId::new(2), object: a.object };
    let mut engine = Engine::default();
    let budget = Budget::default();
    engine.apply(&program, &inserts, &budget).unwrap();
    let low_at_3 = |engine: &Engine| engine.authorize(derived, TimestampNs(3),
        |handle| handle.namespace.as_ref() == "public", &budget).unwrap().is_some();
    let low_if_private_added = low_at_3(&engine);
    let roots = engine.leaf_handles(derived, TimestampNs(3), &budget).unwrap().len();
    engine.apply(&program, &[retract], &budget).unwrap();
    let low_if_private_removed = low_at_3(&engine);
    let mut control = Engine::default();
    control.apply(&program, &inserts[..1], &budget).unwrap();
    assert!(low_at_3(&control), "single authorized source control");
    println!("SPO after insert {at_insert:?}; after removing 12 {after_retract:?}; reopened old E {old_after_reopen:?}");
    println!("L2 public-only control true; leaves {roots}; public proof with private added {low_if_private_added}; after removing private {low_if_private_removed}");
    assert_eq!(
        (at_insert, after_retract, old_after_reopen, roots, low_if_private_added, low_if_private_removed),
        (vec![11, 12], vec![11], vec![11, 12], 2, true, true),
        "independent RDF membership and proof authorization"
    );
}
