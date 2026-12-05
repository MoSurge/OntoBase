//! Authorized rule/closure comparison over two real embedded snapshots.
use ontobase_cli_sdk::Embedded;
use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_runtime::catalog_ops::*;
use ontobase_segment::graph::GraphBudget;
use ontobase_traits::*;

#[path = "catalog_diff/bundle.rs"]
mod bundle_recovery;
#[path = "catalog_diff/lake_delivery.rs"]
mod lake_delivery;
#[path = "catalog_diff/memory_api.rs"]
mod memory_protocol;
fn opts() -> DiffOptions {
    DiffOptions {
        closure: ClosureSelection::All,
        graph: GraphBudget {
            max_segments: 8,
            max_nodes: 100,
            max_edges: 1000,
        },
        budget: ReasoningBudget::default(),
    }
}
fn fact(id: u64, protected: bool, until: i64) -> FactChange {
    let node = |n| NodeId::Entity(EntityId::new(1, n).unwrap());
    let mut tags = PolicyTagSet::new();
    if protected {
        tags.insert("secret".into());
    }
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            handle: FactHandle {
                tenant: TenantId(1),
                id: FactId::new(1, id).unwrap(),
                kind: FactKind::Stated,
                namespace: "ns".into(),
                trust: TrustTier::UserDirect,
                policy_tags: tags.into(),
            },
            subject: node(id),
            predicate: PredId::new(2),
            object: EncodedValue::node(node(10)),
            valid: ValidInterval::new(TimestampNs(0), Some(TimestampNs(until))).unwrap(),
            confidence: Confidence::ONE,
            props_ref: None,
        },
    }
}
async fn pin(db: &Embedded) -> DiffSnapshot {
    let host = db.host();
    let version = host.catalog().branch_version(db.branch()).await.unwrap();
    let checkpoint = host
        .storage()
        .entailed_checkpoint(db.branch(), Some(version.head))
        .await
        .unwrap()
        .unwrap();
    DiffSnapshot {
        version,
        rules: checkpoint.rules,
    }
}
#[test]
fn diff_pins_both_epochs_and_applies_row_and_catalog_grants_before_reporting() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let db = Embedded::open(dir.path(), TenantId(1), "main")
                .await
                .unwrap();
            let mut model = OntologyDefinition::new(1, 1);
            for (id, name) in [(1, "type"), (2, "input"), (3, "parent")] {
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
            model.tbox.predicates.insert(
                4,
                Property {
                    name: "label".into(),
                    datatype: Datatype::Utf8,
                    domain: None,
                    range: None,
                },
            );
            model.rbox.subproperty.push((2, 3));
            db.define_schema(&model, SchemaEpoch(0)).await.unwrap();
            let mut literal = fact(3, false, 10);
            literal.fact.predicate = PredId::new(4);
            literal.fact.object = EncodedValue::inline_text("same").unwrap();
            let word = db
                .host()
                .storage()
                .intern_text(db.branch(), "same")
                .await
                .unwrap();
            let mut withdraw = literal.clone();
            withdraw.kind = ChangeKind::Retract;
            let mut reencode = literal.clone();
            reencode.fact.handle.id = FactId::new(1, 4).unwrap();
            reencode.fact.object = EncodedValue::dict_ref(word);

            db.write(
                WriteBatch {
                    changes: vec![fact(1, false, 10), literal],
                    properties: vec![],
                },
                Default::default(),
                None,
            )
            .await
            .unwrap();
            let left = pin(&db).await;
            let ctx = db
                .context("operator", "ns", Some(left.version.head), None)
                .await
                .unwrap();
            // A stored predicate can predate its declaration. Full closure comparison still sees it.
            let mut undeclared = fact(5, false, 10);
            undeclared.fact.predicate = PredId::new(99);
            db.write(
                WriteBatch {
                    changes: vec![
                        fact(1, false, 5),
                        fact(2, true, 20),
                        withdraw,
                        reencode,
                        undeclared,
                    ],
                    properties: vec![],
                },
                Default::default(),
                None,
            )
            .await
            .unwrap();
            let right = pin(&db).await;
            let host = db.host();
            let diff = host
                .diff_entailment(&host, &ctx, left.clone(), right.clone(), opts())
                .await
                .unwrap();
            assert_eq!(diff.rules.added.len(), 0);
            assert_eq!(diff.conclusions.len(), 3);
            for item in &diff.conclusions {
                if item.triple.predicate == PredId::new(99) {
                    assert!(item.added);
                    continue;
                }
                assert!(!item.added);
                assert_eq!(
                    item.valid,
                    ValidInterval::new(TimestampNs(5), Some(TimestampNs(10))).unwrap()
                );
            }
            assert_eq!(diff.page(1, 1).len(), 1);
            let denied = AuthContext {
                principal: "reader".into(),
                ..ctx.clone()
            };
            assert!(matches!(
                host.diff_entailment(&host, &denied, left.clone(), right.clone(), opts())
                    .await,
                Err(Error::PermissionDenied)
            ));
            let mut low = opts();
            low.budget.max_candidates = 0;
            assert!(
                host.diff_entailment(&host, &ctx, left.clone(), right.clone(), low)
                    .await
                    .is_err()
            );
            let wrong = DiffSnapshot {
                rules: [0; 32],
                ..right
            };
            assert!(
                host.diff_entailment(&host, &ctx, left, wrong, opts())
                    .await
                    .is_err()
            );
        });
}
