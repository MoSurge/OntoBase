mod common;

use std::{collections::BTreeMap, sync::Arc};

use common::TestDir;
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;

fn block(reference: PropsRef, text: &'static [u8]) -> PropertyBlock {
    PropertyBlock {
        id: reference,
        fields: BTreeMap::from([(PredId::new(59), Bytes::from_static(text))]),
    }
}

fn fact(tenant: TenantId, props: PropsRef) -> FactChange {
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            handle: FactHandle {
                tenant,
                namespace: "orders".into(),
                id: FactId::new(tenant.0, 2).unwrap(),
                kind: FactKind::Stated,
                trust: TrustTier::SystemVerified,
                policy_tags: Arc::default(),
            },
            subject: NodeId::Entity(EntityId::new(tenant.0, 5).unwrap()),
            predicate: PredId::new(3),
            object: EncodedValue::boolean(true),
            valid: ValidInterval::new(TimestampNs(0), None).unwrap(),
            confidence: Confidence::from_bits(0x3c00).unwrap(),
            props_ref: Some(props),
        },
    }
}

fn options(branch: &BranchName, epoch: u64) -> WriteOptions {
    WriteOptions {
        branch: branch.clone(),
        expected_head: Some(CommitEpoch(epoch)),
    }
}

fn view(branch: &BranchName, epoch: u64) -> SnapshotView {
    SnapshotView {
        branch: branch.clone(),
        commit: CommitEpoch(epoch),
        valid_at: None,
    }
}

#[test]
fn immutable_side_blocks_publish_atomically_and_respect_snapshot_and_tenant() {
    let dir = TestDir::new();
    block_on(async {
        let store = LocalStorage::open(&dir.path, []).unwrap();
        let main = store.ensure_main(TenantId(2)).unwrap();
        let other = store.ensure_main(TenantId(3)).unwrap();
        let reference = PropsRef(42);
        let field = PredId::new(59);
        let bad_reference = PropsRef(43);
        let invalid = WriteBatch {
            properties: vec![block(reference, b"uncommitted")],
            changes: vec![fact(main.tenant, bad_reference)],
        };
        assert!(matches!(
            store.apply_batch(invalid, options(&main, 0)).await,
            Err(Error::NotFound { .. })
        ));
        let write = WriteBatch {
            properties: vec![block(reference, b"first")],
            changes: vec![fact(main.tenant, reference)],
        };
        assert_eq!(
            store
                .apply_batch(write.clone(), options(&main, 0))
                .await
                .unwrap(),
            CommitEpoch(1)
        );
        assert!(matches!(
            store.read_property(reference, field, view(&main, 0)).await,
            Err(Error::NotFound { .. })
        ));
        assert_eq!(
            store
                .read_property(reference, field, view(&main, 1))
                .await
                .unwrap()
                .unwrap(),
            b"first"[..]
        );
        assert_eq!(
            store
                .read_property(reference, PredId::new(0), view(&main, 1))
                .await
                .unwrap(),
            None
        );
        assert!(matches!(
            store.read_property(reference, field, view(&other, 0)).await,
            Err(Error::NotFound { .. })
        ));

        let overwrite = WriteBatch {
            properties: vec![block(reference, b"replacement")],
            ..WriteBatch::default()
        };
        assert!(matches!(
            store.apply_batch(overwrite, options(&main, 1)).await,
            Err(Error::InvalidInput { .. })
        ));
        // A replay with identical bytes preserves visibility at the original epoch.
        assert_eq!(
            store.apply_batch(write, options(&main, 1)).await.unwrap(),
            CommitEpoch(2)
        );
        let unrelated = WriteBatch {
            properties: vec![block(reference, b"other tenant")],
            ..WriteBatch::default()
        };
        let other_head = store
            .apply_batch(unrelated, options(&other, 0))
            .await
            .unwrap();
        assert_eq!(
            store
                .read_property(reference, field, view(&other, other_head.0))
                .await
                .unwrap()
                .unwrap(),
            b"other tenant"[..]
        );
        drop(store);

        let reopened = LocalStorage::open(&dir.path, []).unwrap();
        assert_eq!(
            reopened
                .read_property(reference, field, view(&main, 1))
                .await
                .unwrap()
                .unwrap(),
            b"first"[..]
        );
    });
}
