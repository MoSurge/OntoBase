mod common;
use common::TestDir;
use futures_executor::block_on;
use ontobase_metamodel::OntologyDefinition;
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;
use std::time::Duration;

fn named(tenant: TenantId, name: &str) -> BranchName {
    BranchName {
        tenant,
        name: name.into(),
    }
}
fn definition(epoch: u64) -> Bytes {
    OntologyDefinition::new(epoch, 1).to_bytes().unwrap().into()
}
fn budget(max_candidates: usize) -> ReasoningBudget {
    ReasoningBudget {
        max_candidates,
        ..Default::default()
    }
}
fn batch() -> WriteBatch {
    WriteBatch {
        changes: vec![],
        properties: vec![],
    }
}
#[test]
fn retired_generation_survives_reopen_and_history_is_readable() {
    block_on(async {
        let dir = TestDir::new();
        let tenant = TenantId(1);
        let mut db = LocalStorage::open(&dir.path, []).unwrap();
        let main = db.ensure_main(tenant).unwrap();
        let other = db.ensure_main(TenantId(2)).unwrap();
        let a = named(tenant, "a");
        let z = named(tenant, "z");
        db.create_branch(&main, &a).await.unwrap();
        db.create_branch(&main, &z).await.unwrap();
        let top = db.branch_version(&z).await.unwrap();
        assert_eq!(
            db.list_branches(tenant, None, 1).await.unwrap()[0].branch,
            a
        );
        assert_eq!(
            db.list_branches(tenant, Some("a"), 1).await.unwrap()[0].branch,
            main
        );
        assert!(
            db.delete_branch(&db.branch_version(&main).await.unwrap())
                .await
                .is_err()
        );
        let lease = db
            .acquire_write_lease(&top, Duration::from_secs(30))
            .await
            .unwrap();
        let head = db
            .apply_conditional(batch(), MediaBatch::default(), &lease, top.head)
            .await
            .unwrap();
        assert!(matches!(
            db.delete_branch(&top).await,
            Err(Error::Conflict { .. })
        ));
        db.delete_branch(&db.branch_version(&z).await.unwrap())
            .await
            .unwrap();
        for _ in 0..2 {
            assert!(matches!(
                db.read_manifest(&z, None).await,
                Err(Error::Fenced)
            ));
            assert_eq!(db.read_manifest(&z, Some(head)).await.unwrap().commit, head);
            assert!(matches!(
                db.intern_text(&z, "blocked").await,
                Err(Error::Fenced)
            ));
            assert!(db.create_branch(&main, &z).await.is_err());
            assert!(matches!(
                db.apply_conditional(batch(), MediaBatch::default(), &lease, head)
                    .await,
                Err(Error::Fenced)
            ));
            assert_eq!(db.list_branches(tenant, None, 9).await.unwrap().len(), 2);
            assert_eq!(
                db.list_branches(other.tenant, None, 9).await.unwrap()[0].branch,
                other
            );
            drop(db);
            db = LocalStorage::open(&dir.path, []).unwrap();
        }
        let next = named(tenant, "new");
        db.create_branch(&main, &next).await.unwrap();
        let n = db.branch_version(&next).await.unwrap();
        assert!(n.generation > top.generation);
        assert!(
            db.apply_batch(
                batch(),
                WriteOptions {
                    branch: next,
                    expected_head: None
                }
            )
            .await
            .unwrap()
                > head
        );
    });
}
#[test]
fn leases_expire_are_superseded_and_never_resurrect_after_restart() {
    block_on(async {
        let dir = TestDir::new();
        let mut db = LocalStorage::open(&dir.path, []).unwrap();
        let main = db.ensure_main(TenantId(1)).unwrap();
        let pin = db.branch_version(&main).await.unwrap();
        let old = db
            .acquire_write_lease(&pin, Duration::from_secs(90))
            .await
            .unwrap();
        let short = db
            .acquire_write_lease(&pin, Duration::from_nanos(1))
            .await
            .unwrap();
        assert!(matches!(
            db.apply_conditional(batch(), MediaBatch::default(), &old, pin.head)
                .await,
            Err(Error::Fenced)
        ));
        assert!(matches!(
            db.apply_conditional(batch(), MediaBatch::default(), &short, pin.head)
                .await,
            Err(Error::LeaseExpired)
        ));
        drop(db);
        db = LocalStorage::open(&dir.path, []).unwrap();
        assert!(matches!(
            db.apply_conditional(batch(), MediaBatch::default(), &short, pin.head)
                .await,
            Err(Error::Fenced)
        ));
        let current = db
            .acquire_write_lease(&pin, Duration::from_secs(30))
            .await
            .unwrap();
        assert!(current.token > short.token);
        assert!(matches!(
            db.apply_conditional(batch(), MediaBatch::default(), &old, CommitEpoch(u64::MAX))
                .await,
            Err(Error::Fenced)
        ));
        let foreign = WriteLease::issued(named(TenantId(6), "absent"), 1, 1);
        assert!(matches!(
            db.apply_conditional(batch(), MediaBatch::default(), &foreign, CommitEpoch(2))
                .await,
            Err(Error::Fenced)
        ));
        let guessed = WriteLease::issued(main.clone(), pin.generation, current.token);
        assert!(matches!(
            db.apply_conditional(batch(), MediaBatch::default(), &guessed, pin.head)
                .await,
            Err(Error::Fenced)
        ));
        let commit = db
            .apply_conditional(batch(), MediaBatch::default(), &current, pin.head)
            .await
            .unwrap();
        assert!(matches!(
            db.apply_conditional(batch(), MediaBatch::default(), &current, pin.head)
                .await,
            Err(Error::Conflict { .. })
        ));
        assert_eq!(db.branch_version(&main).await.unwrap().head, commit);
    })
}
#[test]
fn schema_cas_never_leaves_an_unreferenced_model_and_pinned_warmup_is_read_only() {
    block_on(async {
        let dir = TestDir::new();
        let mut db = LocalStorage::open(&dir.path, []).unwrap();
        let main = db.ensure_main(TenantId(1)).unwrap();
        let initial = db.branch_version(&main).await.unwrap();
        let snap = db.publish_schema(&initial, definition(1)).await.unwrap();
        assert!(matches!(
            db.publish_schema(&initial, definition(2)).await,
            Err(Error::Conflict { .. })
        ));
        assert!(
            db.read_ontology(main.tenant, SchemaEpoch(2))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.read_manifest(&main, Some(initial.head))
                .await
                .unwrap()
                .schema,
            initial.schema
        );
        let current = db.branch_version(&main).await.unwrap();
        db.warmup(&WarmupHint {
            view: initial.clone(),
            max_segments: 0,
            max_bytes: 0,
        })
        .await
        .unwrap();
        assert_eq!(db.branch_version(&main).await.unwrap(), current);
        db.publish_entailed(
            &main,
            None,
            EntailedCheckpoint {
                epoch: snap.commit,
                schema: snap.schema,
                rules: [1; 32],
                recovery: Bytes::new(),
            },
            vec![],
        )
        .await
        .unwrap();
        assert!(matches!(
            db.publish_schema(&current, definition(2)).await,
            Err(Error::Unsupported { .. })
        ));
        drop(db);
        db = LocalStorage::open(&dir.path, []).unwrap();
        assert_eq!(db.branch_version(&main).await.unwrap(), current);
        assert!(
            db.read_ontology(main.tenant, SchemaEpoch(2))
                .await
                .unwrap()
                .is_none()
        );
        let side = DiffSnapshot {
            version: current,
            rules: [1; 32],
        };
        assert!(
            db.diff_rules(&side, &side, budget(32))
                .await
                .unwrap()
                .added
                .is_empty()
        );
        assert!(matches!(
            db.diff_rules(&side, &side, budget(0)).await,
            Err(Error::ReasoningBudget { .. })
        ));
        assert!(
            db.diff_rules(
                &side,
                &DiffSnapshot {
                    rules: [9; 32],
                    ..side.clone()
                },
                budget(32)
            )
            .await
            .is_err()
        );
    });
}

#[test]
fn catalog_diff_compares_independent_branch_programs_at_their_exact_checkpoints() {
    block_on(async {
        use ontobase_metamodel::{Datatype, Property};
        let dir = TestDir::new();
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let main = db.ensure_main(TenantId(4)).unwrap();
        let fork = named(main.tenant, "simulation");
        db.create_branch(&main, &fork).await.unwrap();
        let mut sides = Vec::new();
        for (epoch, branch) in [(1, main), (2, fork)] {
            let mut model = OntologyDefinition::new(epoch, 1);
            model.tbox.predicates.insert(
                2,
                Property {
                    name: "links".into(),
                    datatype: Datatype::Node,
                    domain: None,
                    range: None,
                },
            );
            if epoch == 1 {
                model.rbox.transitive.insert(2);
            } else {
                model.rbox.symmetric.insert(2);
            }
            let expected = db.branch_version(&branch).await.unwrap();
            let snap = db
                .publish_schema(&expected, Bytes::from(model.to_bytes().unwrap()))
                .await
                .unwrap();
            let rules = [epoch as u8; 32];
            db.publish_entailed(
                &branch,
                None,
                EntailedCheckpoint {
                    epoch: snap.commit,
                    schema: snap.schema,
                    rules,
                    recovery: Bytes::new(),
                },
                vec![],
            )
            .await
            .unwrap();
            sides.push(DiffSnapshot {
                version: db.branch_version(&branch).await.unwrap(),
                rules,
            });
        }
        let delta = db
            .diff_rules(&sides[0], &sides[1], budget(100))
            .await
            .unwrap();
        assert_eq!(delta.removed, [RuleClause::Transitive(PredId::new(2))]);
        assert_eq!(delta.added, [RuleClause::Symmetric(PredId::new(2))]);
        let wrong = DiffSnapshot {
            version: BranchVersion {
                generation: sides[0].version.generation,
                ..sides[1].version.clone()
            },
            rules: sides[1].rules,
        };
        assert!(matches!(
            db.diff_rules(&sides[0], &wrong, budget(100)).await,
            Err(Error::Fenced)
        ));
    })
}
