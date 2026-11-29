mod common;

use std::sync::Arc;

use common::TestDir;
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;

#[test]
fn catalog_recovers_schema_branch_head_and_immutable_segment() {
    let dir = TestDir::new();
    let tenant = TenantId(11);
    let predicate = PredId::new(17);
    let schema = ImmutableTBox {
        epoch: SchemaEpoch(5),
        concepts: Arc::from([(ConceptId::new(tenant.0, 1).unwrap(), "invoice".into())]),
        predicates: Arc::from([PredicateDefinition {
            id: predicate,
            name: "total".into(),
            value_type: ValueType::Decimal128 {
                scale: DecimalScale::new(2).unwrap(),
            },
        }]),
    };
    let payload = Bytes::from_static(b"logical segment payload");
    block_on(async {
        let main;
        let segment;
        {
            let store = LocalStorage::open(&dir.path, [predicate]).unwrap();
            main = store.ensure_main(tenant).unwrap();
            store.register_schema(tenant, &schema).unwrap();
            segment = store.put_segment(4, payload.clone()).unwrap();
            let delta = ManifestDelta {
                expected_head: CommitEpoch(0),
                next: SemanticSnapshot {
                    branch: main.clone(),
                    commit: CommitEpoch(1),
                    schema: schema.epoch,
                    segment_checkpoint: CommitEpoch(0),
                    segments: Arc::from([segment]),
                    lake: Some(LakeSnapshots {
                        objects: 7,
                        stated_facts: 8,
                        inferred_facts: 9,
                    }),
                },
            };
            let published = store.commit_manifest(delta.clone()).await.unwrap();
            assert_eq!(published.commit, CommitEpoch(1));
            assert_eq!(published.segments.as_ref(), &[segment]);
            assert_eq!(published.lake, delta.next.lake);
            assert!(matches!(
                store.commit_manifest(delta).await,
                Err(Error::Conflict { .. })
            ));
        }
        assert!(LocalStorage::open(&dir.path, []).is_err());
        let store = LocalStorage::open(&dir.path, [predicate]).unwrap();
        let actual = store.current_tbox(tenant, &main).unwrap();
        assert_eq!(actual.epoch, schema.epoch);
        assert_eq!(actual.concepts, schema.concepts);
        assert_eq!(actual.predicates[0].id, predicate);
        assert_eq!(
            actual.predicates[0].value_type,
            schema.predicates[0].value_type
        );
        assert!(matches!(
            store.current_tbox(TenantId(12), &main),
            Err(Error::PermissionDenied)
        ));
        let restored = store.open_segment(segment).await.unwrap();
        assert_eq!(restored.id, segment);
        assert_eq!(restored.node_count, 4);
        assert_eq!(restored.contents, payload);
        // A successful CAS from 1 proves the durable head includes the catalog publication.
        let next = store
            .apply_batch(
                WriteBatch::default(),
                WriteOptions {
                    branch: main,
                    expected_head: Some(CommitEpoch(1)),
                },
            )
            .await
            .unwrap();
        assert_eq!(next, CommitEpoch(2));
    });
}

fn dictionary_fact(branch: &BranchName, id: u64) -> FactChange {
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(branch.tenant.0, 1).unwrap(),
                tenant: branch.tenant,
                namespace: "catalog-test".into(),
                kind: FactKind::Stated,
                trust: TrustTier::SystemVerified,
                policy_tags: Arc::default(),
            },
            subject: NodeId::Entity(EntityId::new(branch.tenant.0, 2).unwrap()),
            predicate: PredId::new(5),
            object: EncodedValue::dict_ref(id),
            valid: ValidInterval::new(TimestampNs(2), None).unwrap(),
            confidence: Confidence::from_bits(0x3c00).unwrap(),
            props_ref: None,
        },
    }
}

#[test]
fn catalog_fork_copies_dictionary_and_rejects_unpublished_references() {
    let dir = TestDir::new();
    let tenant = TenantId(11);
    block_on(async {
        let store = LocalStorage::open(&dir.path, []).unwrap();
        let main = store.ensure_main(tenant).unwrap();
        let other = store.ensure_main(TenantId(12)).unwrap();
        let inherited = store
            .intern_text(&main, "shared at the baseline")
            .await
            .unwrap();
        let draft = BranchName {
            tenant,
            name: "draft".into(),
        };
        store.create_branch(&main, &draft).await.unwrap();
        assert_eq!(
            store.resolve_text(&draft, inherited).await.unwrap(),
            "shared at the baseline"
        );
        let storage: &dyn StorageBackend = &store;
        let draft_ids = storage
            .intern_texts(
                &draft,
                &["only in draft", "shared at the baseline", "only in draft"],
            )
            .await
            .unwrap();
        let draft_id = draft_ids[0];
        assert_eq!(draft_ids, [draft_id, inherited, draft_id]);
        let main_id = store.intern_text(&main, "only in main").await.unwrap();
        for (branch, id) in [(&main, draft_id), (&draft, main_id), (&other, inherited)] {
            assert!(matches!(
                store.resolve_text(branch, id).await,
                Err(Error::NotFound { .. })
            ));
            let batch = WriteBatch {
                changes: vec![dictionary_fact(branch, id)],
                ..Default::default()
            };
            let options = WriteOptions {
                branch: branch.clone(),
                expected_head: Some(CommitEpoch(0)),
            };
            assert!(matches!(
                store.apply_batch(batch, options).await,
                Err(Error::NotFound { .. })
            ));
        }
        let actual = WriteBatch {
            changes: vec![dictionary_fact(&draft, inherited)],
            ..Default::default()
        };
        assert_eq!(
            store
                .apply_batch(
                    actual,
                    WriteOptions {
                        branch: draft,
                        expected_head: Some(CommitEpoch(0))
                    }
                )
                .await
                .unwrap(),
            CommitEpoch(1)
        );
    });
}
