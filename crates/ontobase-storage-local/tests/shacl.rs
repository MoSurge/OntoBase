mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use common::TestDir;
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_metamodel::{
    Datatype, Literal, NodeShape, OntologyDefinition, PathStep, Property, PropertyShape,
};
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;

const TENANT: TenantId = TenantId(71);
const TYPE: u32 = 1;
const OWNER: u32 = 2;
const TEAM: u32 = 3;
const SCORE: u32 = 4;
const LABEL: u32 = 5;

fn entity(n: u64) -> NodeId {
    NodeId::Entity(EntityId::new(TENANT.0, n).unwrap())
}
fn class(n: u64) -> ConceptId {
    ConceptId::new(TENANT.0, n).unwrap()
}
fn raw(n: NodeId) -> u64 {
    u64::from_be_bytes(n.to_be_bytes())
}
fn reference(n: u64) -> EncodedValue {
    EncodedValue::node(entity(n))
}

fn definition() -> OntologyDefinition {
    let mut definition = OntologyDefinition::new(1, TYPE);
    for (id, name, datatype) in [
        (TYPE, "type", Datatype::Node),
        (OWNER, "owner", Datatype::Node),
        (TEAM, "team", Datatype::Node),
        (SCORE, "score", Datatype::Int64),
        (LABEL, "label", Datatype::Utf8),
    ] {
        definition.tbox.predicates.insert(
            id,
            Property {
                name: name.into(),
                datatype,
                domain: None,
                range: None,
            },
        );
    }
    definition
}

async fn activate(db: &LocalStorage, definition: &OntologyDefinition) -> BranchName {
    let branch = db.ensure_main(TENANT).unwrap();
    db.register_ontology(TENANT, definition).unwrap();
    let mut next = db.read_manifest(&branch, None).await.unwrap();
    let expected_head = next.commit;
    next.commit = CommitEpoch(expected_head.0 + 1);
    next.schema = SchemaEpoch(definition.epoch);
    db.commit_manifest(ManifestDelta {
        expected_head,
        next,
    })
    .await
    .unwrap();
    branch
}

fn change(
    s: u64,
    p: u32,
    o: EncodedValue,
    start: i64,
    end: Option<i64>,
    kind: ChangeKind,
) -> FactChange {
    FactChange {
        kind,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(TENANT.0, s).unwrap(),
                tenant: TENANT,
                namespace: "shape-tests".into(),
                kind: FactKind::Stated,
                trust: TrustTier::UserDirect,
                policy_tags: Arc::default(),
            },
            subject: entity(s),
            predicate: PredId::new(p),
            object: o,
            valid: ValidInterval::new(TimestampNs(start), end.map(TimestampNs)).unwrap(),
            confidence: Confidence::from_bits(0x3c00).unwrap(),
            props_ref: None,
        },
    }
}

async fn write(
    db: &LocalStorage,
    branch: &BranchName,
    changes: Vec<FactChange>,
) -> Result<CommitEpoch> {
    db.apply_batch(
        WriteBatch {
            changes,
            ..Default::default()
        },
        WriteOptions {
            branch: branch.clone(),
            expected_head: None,
        },
    )
    .await
}

#[test]
fn rejected_action_publishes_neither_receipt_nor_partial_effects() {
    let dir = TestDir::new();
    block_on(async {
        let mut model = definition();
        model.cbox.shapes.push(NodeShape {
            id: "one-owner".into(),
            target_nodes: vec![raw(entity(1))],
            properties: vec![PropertyShape {
                path: vec![PathStep::Forward(OWNER)],
                max_count: Some(1),
                ..Default::default()
            }],
            ..Default::default()
        });
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let branch = activate(&db, &model).await;
        let head = db.read_manifest(&branch, None).await.unwrap().commit;
        let key = ActionReceiptKey {
            branch: branch.clone(),
            principal: "operator".into(),
            namespace: "shape-tests".into(),
            action: "set-owner".into(),
            key: "42".into(),
        };
        let mut req = ActionCommit {
            key: key.clone(),
            request_hash: [1; 32],
            expected_head: head,
            writes: WriteBatch {
                changes: [2, 3]
                    .map(|n| change(1, OWNER, reference(n), 0, None, ChangeKind::Insert))
                    .into(),
                ..Default::default()
            },
            output: Bytes::from_static(b"ok"),
            control: ActionControl::new(std::time::Duration::from_secs(10)),
        };
        assert!(matches!(
            db.commit_action(req.clone()).await,
            Err(Error::ConstraintViolations { .. })
        ));
        assert_eq!(db.read_manifest(&branch, None).await.unwrap().commit, head);
        assert!(
            db.lookup_action_receipt(&key, req.request_hash)
                .await
                .unwrap()
                .is_none()
        );
        // Either single edge satisfies maxCount; success here also proves both
        // rejected edges were absent and the rejected key remained reusable.
        req.writes.changes.remove(0);
        req.request_hash = [2; 32];
        let saved = db.commit_action(req.clone()).await.unwrap();
        assert_eq!(
            db.lookup_action_receipt(&key, req.request_hash)
                .await
                .unwrap(),
            Some(saved)
        );
    });
}

#[test]
fn validation_reopens_schema_and_checks_connected_candidate_changes_atomically() {
    let dir = TestDir::new();
    block_on(async {
        let mut def = definition();
        let person = raw(NodeId::Concept(class(1)));
        let employee = raw(NodeId::Concept(class(2)));
        def.tbox
            .classes
            .extend([(person, "Person".into()), (employee, "Employee".into())]);
        def.tbox.subclass.push((employee, person));
        let score = PropertyShape {
            path: vec![PathStep::Forward(SCORE)],
            min_count: Some(1),
            max_count: Some(1),
            datatype: Some(Datatype::Int64),
            min_inclusive: Some(Literal::Int64(1)),
            max_inclusive: Some(Literal::Int64(9)),
            allowed_values: Some(vec![Literal::Int64(3), Literal::Int64(6)]),
            ..Default::default()
        };
        let label = PropertyShape {
            path: vec![PathStep::Forward(LABEL)],
            pattern: Some("^ID-[0-9]+$".into()),
            ..Default::default()
        };
        def.cbox.shapes.push(NodeShape {
            id: "person".into(),
            target_classes: vec![person],
            closed: true,
            ignored_predicates: vec![TYPE],
            properties: vec![score, label],
            ..Default::default()
        });
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let branch = activate(&db, &def).await;
        let typing = change(
            1,
            TYPE,
            EncodedValue::node(NodeId::Concept(class(2))),
            0,
            None,
            ChangeKind::Insert,
        );
        let three = change(
            1,
            SCORE,
            EncodedValue::int64(3),
            0,
            None,
            ChangeKind::Insert,
        );
        let head = write(&db, &branch, vec![typing, three.clone()])
            .await
            .unwrap();
        drop(db);
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let invalid = db.intern_text(&branch, "invalid-ID").await.unwrap();
        let changes = vec![
            FactChange {
                kind: ChangeKind::Retract,
                ..three
            },
            change(
                1,
                SCORE,
                EncodedValue::int64(-1),
                0,
                None,
                ChangeKind::Insert,
            ),
            change(
                1,
                LABEL,
                EncodedValue::dict_ref(invalid),
                0,
                None,
                ChangeKind::Insert,
            ),
            change(1, OWNER, reference(99), 0, None, ChangeKind::Insert),
        ];
        let Err(Error::ConstraintViolations { violations }) = write(&db, &branch, changes).await
        else {
            panic!("expected violations")
        };
        let report: BTreeSet<_> = violations
            .iter()
            .map(|v| (v.constraint.as_str(), v.path.join("/")))
            .collect();
        for (c, p) in [
            ("closed", OWNER),
            ("pattern", LABEL),
            ("minInclusive", SCORE),
            ("in", SCORE),
        ] {
            assert!(report.contains(&(c, p.to_string())), "{violations:?}");
        }
        assert!(
            violations.iter().all(|v| v.focus_node == entity(1)
                && v.shape_id == "person"
                && !v.message.is_empty())
        );
        assert_eq!(db.read_manifest(&branch, None).await.unwrap().commit, head);
    });
}

#[test]
fn shortening_a_value_type_revalidates_the_focus_reached_by_the_path() {
    let dir = TestDir::new();
    block_on(async {
        let mut def = definition();
        let required = NodeId::Concept(class(8));
        def.tbox.classes.insert(raw(required), "Unit".into());
        def.cbox.shapes.push(NodeShape {
            id: "owner-team-class".into(),
            target_nodes: vec![raw(entity(4))],
            properties: vec![PropertyShape {
                path: vec![PathStep::Inverse(OWNER), PathStep::Forward(TEAM)],
                class: Some(raw(required)),
                ..Default::default()
            }],
            ..Default::default()
        });
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let branch = activate(&db, &def).await;
        let first = write(
            &db,
            &branch,
            vec![
                change(1, OWNER, reference(4), 20, Some(60), ChangeKind::Insert),
                change(1, TEAM, reference(3), 0, None, ChangeKind::Insert),
                change(
                    3,
                    TYPE,
                    EncodedValue::node(required),
                    0,
                    None,
                    ChangeKind::Insert,
                ),
            ],
        )
        .await
        .unwrap();
        let err = write(
            &db,
            &branch,
            vec![change(
                3,
                TYPE,
                EncodedValue::node(required),
                0,
                Some(30),
                ChangeKind::Insert,
            )],
        )
        .await;
        let Err(Error::ConstraintViolations { violations }) = err else {
            panic!("expected sh:class violation")
        };
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].focus_node, entity(4));
        assert_eq!(violations[0].constraint, "class");
        assert_eq!(violations[0].path, ["^2", "3"]);
        assert_eq!(first, db.read_manifest(&branch, None).await.unwrap().commit);
        // End class membership and the only path at the same instant.
        write(
            &db,
            &branch,
            vec![
                change(
                    3,
                    TYPE,
                    EncodedValue::node(required),
                    0,
                    Some(30),
                    ChangeKind::Insert,
                ),
                change(1, OWNER, reference(4), 20, Some(30), ChangeKind::Insert),
            ],
        )
        .await
        .unwrap();
    });
}

#[test]
fn concurrent_writers_revalidate_max_count_at_the_winning_head() {
    let dir = TestDir::new();
    let db = LocalStorage::open(&dir.path, []).unwrap();
    let mut def = definition();
    def.cbox.shapes.push(NodeShape {
        id: "one-score".into(),
        target_nodes: vec![raw(entity(1))],
        properties: vec![PropertyShape {
            path: vec![PathStep::Forward(SCORE)],
            max_count: Some(1),
            ..Default::default()
        }],
        ..Default::default()
    });
    let branch = block_on(activate(&db, &def));
    let barrier = std::sync::Barrier::new(2);
    let attempt = |value| {
        barrier.wait();
        block_on(write(
            &db,
            &branch,
            vec![change(
                1,
                SCORE,
                EncodedValue::int64(value),
                0,
                None,
                ChangeKind::Insert,
            )],
        ))
    };
    let results = std::thread::scope(|s| {
        let a = s.spawn(|| attempt(3));
        let b = s.spawn(|| attempt(6));
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(results.iter().filter(|r|matches!(r,Err(Error::ConstraintViolations{violations}) if violations.len()==1 && violations[0].constraint=="maxCount")).count(),1);
    assert_eq!(
        block_on(db.read_manifest(&branch, None)).unwrap().commit,
        CommitEpoch(2)
    );
}

#[test]
fn cardinality_counts_inline_and_dictionary_encodings_of_one_text_once() {
    let dir = TestDir::new();
    block_on(async {
        let mut def = definition();
        def.cbox.shapes.push(NodeShape {
            id: "two-labels".into(),
            target_nodes: vec![raw(entity(1))],
            properties: vec![PropertyShape {
                path: vec![PathStep::Forward(LABEL)],
                min_count: Some(2),
                ..Default::default()
            }],
            ..Default::default()
        });
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let branch = activate(&db, &def).await;
        db.train_dictionary(&branch, &["red", "blue"]).unwrap();
        let red_id = db.intern_text(&branch, "red").await.unwrap();
        let inline = EncodedValue::inline_text("red").unwrap();
        let red = EncodedValue::dict_ref(red_id);
        let label = |term| change(1, LABEL, term, 0, None, ChangeKind::Insert);
        let head = db.read_manifest(&branch, None).await.unwrap().commit;
        drop(db);
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let error = write(&db, &branch, vec![label(inline), label(red)]).await;
        let Err(Error::ConstraintViolations { violations }) = error else {
            panic!("two encodings of red must fail minCount=2")
        };
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].constraint, "minCount");
        assert_eq!(violations[0].focus_node, entity(1));
        assert_eq!(db.read_manifest(&branch, None).await.unwrap().commit, head);
        let blue = EncodedValue::inline_text("blue").unwrap();
        write(&db, &branch, vec![label(inline), label(red), label(blue)])
            .await
            .unwrap();
        assert_eq!(db.lookup_text_id(&branch, "blue").await.unwrap(), None);
    });
}

#[test]
fn inverse_paths_join_short_text_aliases_and_revalidate_on_retraction() {
    for label_is_inline in [true, false] {
        let dir = TestDir::new();
        block_on(async {
            let mut def = definition();
            const TAG: u32 = 6;
            def.tbox.predicates.insert(
                TAG,
                Property {
                    name: "tag".into(),
                    datatype: Datatype::Utf8,
                    domain: None,
                    range: None,
                },
            );
            def.cbox.shapes.push(NodeShape {
                id: "label-needs-tag".into(),
                target_nodes: vec![raw(entity(1))],
                properties: vec![PropertyShape {
                    path: vec![PathStep::Forward(LABEL), PathStep::Inverse(TAG)],
                    min_count: Some(1),
                    ..Default::default()
                }],
                ..Default::default()
            });
            let db = LocalStorage::open(&dir.path, []).unwrap();
            let branch = db.ensure_main(TENANT).unwrap();
            db.train_dictionary(&branch, &["red", "blue"]).unwrap();
            let id = db.intern_text(&branch, "red").await.unwrap();
            let inline = EncodedValue::inline_text("red").unwrap();
            let reference = EncodedValue::dict_ref(id);
            let (label, tag) = if label_is_inline {
                (inline, reference)
            } else {
                (reference, inline)
            };
            let prior = change(10, TAG, tag, 0, None, ChangeKind::Insert);
            write(&db, &branch, vec![prior.clone()]).await.unwrap();
            activate(&db, &def).await;
            drop(db);
            let db = LocalStorage::open(&dir.path, []).unwrap();
            let head = write(
                &db,
                &branch,
                vec![change(1, LABEL, label, 0, None, ChangeKind::Insert)],
            )
            .await
            .unwrap();
            let failure = write(
                &db,
                &branch,
                vec![FactChange {
                    kind: ChangeKind::Retract,
                    ..prior
                }],
            )
            .await;
            let Err(Error::ConstraintViolations { violations }) = failure else {
                panic!("the old inverse path must identify the remote focus")
            };
            assert_eq!(violations.len(), 1);
            assert_eq!(violations[0].focus_node, entity(1));
            assert_eq!(violations[0].constraint, "minCount");
            assert_eq!(violations[0].path, ["5", "^6"]);
            assert_eq!(db.read_manifest(&branch, None).await.unwrap().commit, head);
        });
    }
}

// The oracle holds the entire bounded fixture and recomputes all focus nodes
// at every integer business time. It shares no paths, indexes or dirty-set
// machinery with the production validator.
type Rows = BTreeMap<(u64, u32, u64, i64), Option<i64>>;
fn oracle(rows: &Rows) -> BTreeSet<NodeId> {
    let mut bad = BTreeSet::new();
    for t in -1..=8 {
        let active: Vec<_> = rows
            .iter()
            .filter(|((_, _, _, start), end)| *start <= t && end.is_none_or(|end| t < end))
            .map(|(key, _)| *key)
            .collect();
        for f in 0..4 {
            let owners: BTreeSet<_> = active
                .iter()
                .filter(|(_, p, o, _)| *p == OWNER && *o == f)
                .map(|(s, _, _, _)| *s)
                .collect();
            let teams: BTreeSet<_> = active
                .iter()
                .filter(|(s, p, _, _)| *p == TEAM && owners.contains(s))
                .map(|(_, _, o, _)| *o)
                .collect();
            if teams.len() > 1 {
                bad.insert(entity(f));
            }
        }
    }
    bad
}

#[test]
fn incremental_inverse_path_and_temporal_cardinality_match_full_oracle() {
    let dir = TestDir::new();
    block_on(async {
        let mut def = definition();
        def.cbox.shapes.push(NodeShape {
            id: "one-team".into(),
            target_nodes: (0..4).map(|n| raw(entity(n))).collect(),
            properties: vec![PropertyShape {
                path: vec![PathStep::Inverse(OWNER), PathStep::Forward(TEAM)],
                max_count: Some(1),
                ..Default::default()
            }],
            ..Default::default()
        });
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let branch = activate(&db, &def).await;
        // Team 21 starts exactly when team 20 ends. They may coexist in a history scan.
        let mut rows = Rows::from([
            ((10, OWNER, 0, -1), None),
            ((10, TEAM, 20, -1), Some(3)),
            ((10, TEAM, 21, 3), None),
        ]);
        let initial = rows
            .iter()
            .map(|(&(s, p, o, t), &end)| change(s, p, reference(o), t, end, ChangeKind::Insert))
            .collect();
        write(&db, &branch, initial).await.unwrap();
        let mut seed = 271828183u64;
        let mut draw = |limit| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 32) % limit
        };
        let mut rejected = 0;
        for _ in 0..150 {
            let mut next = rows.clone();
            let mut changes = Vec::new();
            for _ in 0..=draw(3) {
                let s = 10 + draw(4);
                let (p, o) = if draw(2) == 0 {
                    (OWNER, draw(4))
                } else {
                    (TEAM, 20 + draw(3))
                };
                let start = draw(7) as i64 - 1;
                let end = (draw(3) != 0).then(|| start + 1 + draw(2) as i64);
                let kind = if draw(4) == 0 {
                    ChangeKind::Retract
                } else {
                    ChangeKind::Insert
                };
                let key = (s, p, o, start);
                match kind {
                    ChangeKind::Insert => {
                        next.insert(key, end);
                    }
                    ChangeKind::Retract => {
                        next.remove(&key);
                    }
                }
                changes.push(change(s, p, reference(o), start, end, kind));
            }
            let bad = oracle(&next);
            match write(&db, &branch, changes).await {
                Ok(_) => {
                    assert!(bad.is_empty());
                    rows = next;
                }
                Err(Error::ConstraintViolations { violations }) => {
                    let actual: BTreeSet<_> = violations.iter().map(|v| v.focus_node).collect();
                    assert_eq!(actual, bad);
                    assert!(
                        violations
                            .iter()
                            .all(|v| v.constraint == "maxCount" && v.path == ["^2", "3"])
                    );
                    rejected += 1;
                }
                other => panic!("unexpected outcome {other:?}"),
            }
        }
        assert!(rejected > 0 && rejected < 150);
    });
}
