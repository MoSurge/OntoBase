//! Scope, freshness, bounded ownership and integrity checks on real portable bytes.
#![forbid(unsafe_code)]

use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_reasoner::ReasoningSession;
use ontobase_runtime::OntoBaseBuilder;
use ontobase_storage_local::{LocalStorage, warm::shred::WarmValue};
use ontobase_traits::*;
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

struct Policy(AtomicU64);
#[async_trait]
impl SecurityEvaluator for Policy {
    async fn memory_access_domain(&self, _: &AuthContext) -> Result<Option<Bytes>> {
        Ok(match self.0.load(Ordering::Acquire) {
            0 => None,
            1 => Some(Bytes::new()),
            n => Some(n.to_be_bytes().to_vec().into()),
        })
    }
    async fn authorize_catalog(
        &self,
        ctx: &AuthContext,
        b: &BranchName,
        op: CatalogPermission,
    ) -> Result<()> {
        if matches!(op, CatalogPermission::PublishLake)
            && *b == ctx.snapshot.branch
            && ctx.policy_tags.contains("reader")
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    async fn filter_facts(&self, ctx: &AuthContext, fs: &[FactHandle]) -> Result<RoaringBitmap> {
        Ok(fs
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                f.namespace == ctx.namespace
                    && f.tenant == ctx.snapshot.branch.tenant
                    && f.policy_tags.is_subset(&ctx.policy_tags)
            })
            .map(|(i, _)| i as u32)
            .collect())
    }
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Ok(RoaringBitmap::new())
    }
    async fn historical_grants(&self, c: &AuthContext, fs: &[FactHandle]) -> Result<HistoryGrants> {
        HistoryGrants::time_invariant(&self.filter_facts(c, fs).await?, fs.len())
    }
}
#[async_trait]
impl ActionRuntime for Policy {
    async fn invoke(&self, _: ActionInvocation, _: &AuthContext) -> Result<ActionOutcome> {
        Err(Error::PermissionDenied)
    }
}
#[async_trait]
impl FederationProvider for Policy {
    async fn resolve_table_provider(&self, _: &VirtualMappingId) -> Result<TableHandle> {
        Err(Error::PermissionDenied)
    }
}

#[test]
fn archive_rechecks_grants_expiry_integrity_and_quota() {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(panel())
        .unwrap();
}

async fn panel() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let tenant = TenantId(7);
    let store = Arc::new(LocalStorage::open(dir.path().join("first"), [])?);
    let branch = store.ensure_main(tenant)?;
    let mut model = OntologyDefinition::new(1, 1);
    model.tbox.classes.insert(
        u64::from_be_bytes(ConceptId::new(7, 1)?.to_be_bytes()),
        "Record".into(),
    );
    for (id, name) in [(1, "type"), (2, "link")] {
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
    store.register_ontology(tenant, &model)?;
    let mut next = store.read_manifest(&branch, None).await?;
    next.commit = CommitEpoch(1);
    next.schema = SchemaEpoch(1);
    store
        .commit_manifest(ManifestDelta {
            expected_head: CommitEpoch(0),
            next,
        })
        .await?;
    let reasoner = Arc::new(
        ReasoningSession::open(
            store.clone(),
            store.clone(),
            branch.clone(),
            None,
            vec![],
            Default::default(),
            Default::default(),
        )
        .await?,
    );
    let policy = Arc::new(Policy(AtomicU64::new(2)));
    let db = OntoBaseBuilder {
        storage: store.clone(),
        catalog: store.clone(),
        reasoner,
        security: policy.clone(),
        action_runtime: policy.clone(),
        federation: policy.clone(),
    }
    .build();
    db.reasoner()
        .submit_committed(&branch, CommitEpoch(1))
        .await?;
    let id = FactId::new(7, 42)?;
    let row = FactRecord {
        handle: FactHandle {
            id,
            tenant,
            namespace: "records".into(),
            kind: FactKind::Stated,
            trust: TrustTier::UserDirect,
            policy_tags: Arc::default(),
        },
        subject: NodeId::Entity(EntityId::new(7, 1)?),
        predicate: PredId::new(2),
        object: EncodedValue::node(NodeId::Entity(EntityId::new(7, 2)?)),
        valid: ValidInterval::ALL,
        confidence: Confidence::ONE,
        props_ref: None,
    };
    let commit = db
        .apply_and_entail(
            WriteBatch {
                changes: vec![FactChange {
                    fact: row,
                    kind: ChangeKind::Insert,
                }],
                properties: vec![],
            },
            WriteOptions {
                branch: branch.clone(),
                expected_head: Some(CommitEpoch(1)),
            },
        )
        .await?;
    commit.entailment?;
    let ctx = AuthContext {
        snapshot: SnapshotView {
            branch,
            commit: commit.source,
            valid_at: None,
        },
        principal: "alice".into(),
        namespace: "records".into(),
        policy_tags: ["reader".into()].into(),
    };
    let receipt = db.export_lake(&ctx, Default::default()).await?;
    let limits = BundleLimits {
        max_bytes: 8 << 20,
        max_objects: 1024,
        max_chunk_bytes: 1024,
    };
    let ttl = Duration::from_secs(60);
    let generation = Arc::new(AtomicU64::new(1));
    for invalid in [Duration::ZERO, ttl + Duration::from_nanos(1)] {
        assert!(matches!(
            db.pin_lake_archive(&ctx, &store, limits, invalid, generation.clone())
                .await,
            Err(Error::InvalidInput { .. })
        ));
    }
    let wrong = Arc::new(LocalStorage::open(dir.path().join("second"), [])?);
    assert!(matches!(
        db.pin_lake_archive(&ctx, &wrong, limits, ttl, generation.clone())
            .await,
        Err(Error::PermissionDenied)
    ));
    let huge = BundleLimits {
        max_bytes: 140 << 20,
        ..limits
    };
    let held = db
        .pin_lake_archive(&ctx, &store, huge, ttl, generation.clone())
        .await?;
    assert!(matches!(
        db.clone()
            .pin_lake_archive(&ctx, &store, huge, ttl, generation.clone())
            .await,
        Err(Error::InvalidInput { .. })
    ));
    drop(held);
    drop(
        db.pin_lake_archive(&ctx, &store, huge, ttl, generation.clone())
            .await?,
    );
    let key = WarmValue::Binary(id.to_be_bytes().to_vec());
    let table = "facts_stated";
    let pin = db
        .pin_lake_archive(&ctx, &store, limits, ttl, generation.clone())
        .await?;
    assert!(pin.might_match(&ctx, table, 1, None, &key).await?);
    assert!(
        pin.might_match(&ctx, table, 1, None, &WarmValue::Null)
            .await?
    );
    assert!(pin.might_match(&ctx, table, 1, Some(123), &key).await?);
    assert!(matches!(
        pin.might_match(&ctx, "not-a-table", 1, None, &key).await,
        Err(Error::InvalidInput { .. })
    ));
    let mut outsider = ctx.clone();
    outsider.principal = "bob".into();
    assert!(matches!(
        pin.might_match(&outsider, table, 1, None, &key).await,
        Err(Error::PermissionDenied)
    ));
    outsider = ctx.clone();
    outsider.policy_tags.insert("admin".into());
    assert!(matches!(
        pin.might_match(&outsider, table, 1, None, &key).await,
        Err(Error::PermissionDenied)
    ));
    let expired = db
        .pin_lake_archive(
            &ctx,
            &store,
            limits,
            Duration::from_millis(200),
            generation.clone(),
        )
        .await?;
    tokio::time::sleep(Duration::from_millis(210)).await;
    assert!(matches!(
        expired.might_match(&ctx, table, 1, None, &key).await,
        Err(Error::LeaseExpired)
    ));
    let root = store.lake_directory(&receipt)?.parent().unwrap().to_owned();
    let inventory = root.join("directory.json");
    let original = fs::read(&inventory)?;
    fs::write(&inventory, br#"["","",""]"#)?;
    assert!(matches!(
        db.pin_lake_archive(
            &ctx,
            &store,
            BundleLimits {
                max_objects: 2,
                ..limits
            },
            ttl,
            generation.clone()
        )
        .await,
        Err(Error::InvalidInput {
            field: "lake directory",
            ..
        })
    ));
    fs::write(&inventory, original)?;
    let path = root.join(format!(
        "files/{table}/metadata/{}.puffin",
        receipt.snapshots.stated_facts
    ));
    fs::write(path, b"not valid")?;
    assert!(
        db.pin_lake_archive(&ctx, &store, limits, ttl, generation.clone())
            .await
            .is_err()
    );
    fs::rename(root.join("files"), root.join("moved"))?;
    assert!(pin.might_match(&ctx, table, 1, None, &key).await?);
    let negative = (1000..1020).map(|i| FactId::new(7, i).unwrap().to_be_bytes());
    let mut pruned = 0;
    for id in negative {
        if !pin
            .might_match(&ctx, table, 1, None, &WarmValue::Binary(id.to_vec()))
            .await?
        {
            pruned += 1;
        }
    }
    assert!(pruned > 0);
    for epoch in [3, 1, 0] {
        policy.0.store(epoch, Ordering::Release);
        assert!(matches!(
            pin.might_match(&ctx, table, 1, None, &key).await,
            Err(Error::PermissionDenied | Error::Unsupported { .. })
        ));
    }
    // Even the same effective policy bytes after a revoke/regrant cannot
    // authorize a stale handle.
    generation.fetch_add(1, Ordering::AcqRel);
    policy.0.store(2, Ordering::Release);
    assert!(matches!(
        pin.might_match(&ctx, table, 1, None, &key).await,
        Err(Error::PermissionDenied)
    ));
    println!(
        "lake: expiry, rotation, None, empty, wrong catalog, quota, tampering, isolation and detached files verified"
    );
    Ok(())
}
