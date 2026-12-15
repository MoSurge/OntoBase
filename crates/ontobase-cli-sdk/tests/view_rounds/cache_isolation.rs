//! Keep hypothetical roots and expired historical grants out of warm leases.
use super::*;
use ontobase_query::{CacheMode, QueryEngine, ViewCache};
use ontobase_reasoner::ReasoningSession;
use ontobase_segment::graph::GraphBudget;
use ontobase_storage_local::LocalStorage;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

const DOMAIN: GovernanceView = GovernanceView::AuthorizedDomain;

#[test]
fn what_if_and_proposed_members_do_not_replace_real_projection() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(overlay_control());
}

async fn overlay_control() {
    let directory = tempfile::tempdir().unwrap();
    let [first, _, head] = seed(directory.path(), false).await;
    let db = Embedded::open(directory.path(), TENANT, "main")
        .await
        .unwrap();
    let ctx = db
        .context("operator", "public", Some(first), Some(TimestampNs(4)))
        .await
        .unwrap();
    let host = db.host();
    db.enable_view_cache(0, &ctx, CacheMode::Projection)
        .unwrap();
    let ask = |ctx, query| sparql_bounded_with_view(&db, ctx, query, Default::default(), DOMAIN);
    let native_query = "ASK { <urn:a> <urn:expired> <urn:b> }";
    let native_hit = ask(ctx.clone(), native_query).await.unwrap();
    assert_eq!(native_hit["value"], true);
    let member_hit = ask(ctx.clone(), QUERIES[3]).await.unwrap();
    assert_eq!(member_hit["value"], true);
    assert_eq!(host.view_cache_stats(0), (1, 1));

    let journal = host
        .storage()
        .next_rdf_stated_commit(db.branch(), Some(CommitEpoch(1)), first)
        .await
        .unwrap()
        .unwrap();
    let mut member = journal
        .members
        .into_iter()
        .find(|m| m.change.fact.predicate == PredId::new(3))
        .unwrap();
    member.change.kind = ChangeKind::Retract;
    let member_id = member.change.fact.handle.id;
    let mut session = host
        .query_engine(Default::default())
        .unwrap()
        .open_rdf_with_view(ctx.clone(), Default::default(), DOMAIN)
        .await
        .unwrap();
    let proposed = session
        .preview(&[member], &Default::default())
        .await
        .unwrap();
    assert!(!proposed.stated.iter().any(|row| row.handle.id == member_id));
    let persisted = session.materialize(&Default::default()).await.unwrap();
    assert!(
        persisted
            .stated
            .iter()
            .any(|row| row.handle.id == member_id)
    );
    let mut row = persisted
        .stated
        .into_iter()
        .find(|row| row.handle.id == FactId::new(TENANT.0, 100).unwrap())
        .unwrap();
    // The point projection is clipped to the instant. A native withdrawal
    // must name the original [0,5) assertion from seed(), including its start.
    row.valid = ValidInterval::new(TimestampNs(0), Some(TimestampNs(5))).unwrap();
    let triple = ReasoningTriple {
        subject: row.subject,
        predicate: row.predicate,
        object: row.object,
    };
    let preview = host
        .what_if(
            &ctx,
            SandboxRequest {
                goal: L1Query {
                    subject: Some(row.subject),
                    predicate: row.predicate,
                    object: Some(row.object),
                },
                delta: OverlayDelta {
                    changes: vec![FactChange {
                        kind: ChangeKind::Retract,
                        fact: row,
                    }],
                },
                budget: Default::default(),
            },
        )
        .await
        .unwrap();
    assert!(preview.removed.contains(&triple));
    assert_eq!(host.view_cache_stats(0), (1, 1));
    assert_eq!(native_hit, ask(ctx.clone(), native_query).await.unwrap());
    assert_eq!(member_hit, ask(ctx.clone(), QUERIES[3]).await.unwrap());
    assert_eq!(host.view_cache_stats(0), (3, 1));
    let mut expired = ctx.clone();
    expired.snapshot.valid_at = Some(TimestampNs(5));
    assert_eq!(ask(expired, native_query).await.unwrap()["value"], false);
    assert_eq!(native_hit, ask(ctx, native_query).await.unwrap());
    assert_eq!(host.view_cache_stats(0), (4, 2));
    assert_eq!(
        host.catalog()
            .branch_version(db.branch())
            .await
            .unwrap()
            .head,
        head
    );
    println!(
        "overlay_removed=1 proposed_removed=1 retained=2/2 valid_end_excluded=true persisted_epoch_unchanged=true"
    );
}

/// A replacement catalog can retire historical manifests without changing
/// the data files or the caller's policy generation. Simulate both operations
/// independently while keeping the actual store and proof engine.
struct Catalog {
    store: Arc<LocalStorage>,
    generation: AtomicU64,
    floor: AtomicU64,
}

#[async_trait]
impl CatalogControlPlane for Catalog {
    async fn branch_version(&self, branch: &BranchName) -> Result<BranchVersion> {
        let mut version = self.store.branch_version(branch).await?;
        version.generation = self.generation.load(Ordering::Acquire);
        Ok(version)
    }
    async fn read_manifest(
        &self,
        b: &BranchName,
        at: Option<CommitEpoch>,
    ) -> Result<SemanticSnapshot> {
        if at.is_some_and(|e| e.0 < self.floor.load(Ordering::Acquire)) {
            return Err(Error::NotFound {
                kind: "expired manifest",
                key: "history".into(),
            });
        }
        self.store.read_manifest(b, at).await
    }
    fn current_tbox(&self, t: TenantId, b: &BranchName) -> Result<Arc<ImmutableTBox>> {
        self.store.current_tbox(t, b)
    }
    async fn commit_manifest(&self, _: ManifestDelta) -> Result<SemanticSnapshot> {
        Err(Error::PermissionDenied)
    }
    async fn create_branch(&self, _: &BranchName, _: &BranchName) -> Result<BranchMeta> {
        Err(Error::PermissionDenied)
    }
}

struct Public;
#[async_trait]
impl SecurityEvaluator for Public {
    async fn authorize_rdf_scope(&self, _: &AuthContext) -> Result<()> {
        Ok(())
    }
    async fn memory_access_domain(&self, _: &AuthContext) -> Result<Option<Bytes>> {
        Ok(Some(Bytes::from_static(b"public-epoch-test")))
    }
    async fn filter_facts(&self, ctx: &AuthContext, rows: &[FactHandle]) -> Result<RoaringBitmap> {
        Ok(rows
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.tenant == ctx.snapshot.branch.tenant
                    && r.namespace == ctx.namespace
                    && r.policy_tags.is_empty()
            })
            .map(|(i, _)| i as u32)
            .collect())
    }
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Ok(Default::default())
    }
}
#[async_trait]
impl FederationProvider for Public {
    async fn resolve_table_provider(&self, _: &VirtualMappingId) -> Result<TableHandle> {
        Err(Error::PermissionDenied)
    }
}

#[test]
fn retired_manifest_and_changed_incarnation_never_hit_the_warm_slot() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(expired_control());
}

async fn expired_control() {
    let dir = tempfile::tempdir().unwrap();
    let [epoch, second, head] = seed(dir.path(), false).await;
    let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
    let branch = store.ensure_main(TENANT).unwrap();
    let version = store.branch_version(&branch).await.unwrap();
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
        .await
        .unwrap(),
    );
    reasoner.submit_committed(&branch, head).await.unwrap();
    let catalog = Arc::new(Catalog {
        store: store.clone(),
        generation: version.generation.into(),
        floor: 0.into(),
    });
    let ctx = AuthContext {
        snapshot: SnapshotView {
            branch,
            commit: epoch,
            valid_at: Some(TimestampNs(2)),
        },
        principal: "reader".into(),
        namespace: "public".into(),
        policy_tags: Default::default(),
    };
    let cache = ViewCache::default();
    cache
        .register(0, &ctx, CacheMode::Projection, Arc::new(AtomicU64::new(1)))
        .unwrap();
    let query = QueryEngine::new(
        store,
        catalog.clone(),
        reasoner,
        Arc::new(Public),
        Arc::new(Public),
        Default::default(),
    )
    .unwrap()
    .with_view_cache(cache.clone());
    let open = |ctx| {
        query.open_with_view(
            ctx,
            EntailmentRead::ReadMyWrites,
            GraphBudget {
                max_segments: 8,
                max_nodes: 1024,
                max_edges: 1024,
            },
            Default::default(),
            DOMAIN,
        )
    };
    open(ctx.clone()).await.unwrap();
    open(ctx.clone()).await.unwrap();
    assert_eq!(cache.stats(0), (1, 1));
    catalog.generation.fetch_add(1, Ordering::AcqRel);
    open(ctx.clone()).await.unwrap();
    assert_eq!(cache.stats(0), (1, 2));
    catalog.floor.store(second.0, Ordering::Release);
    assert!(matches!(
        open(ctx.clone()).await,
        Err(Error::NotFound {
            kind: "expired manifest",
            ..
        })
    ));
    assert_eq!(cache.stats(0), (1, 2));
    let mut allowed = ctx;
    allowed.snapshot.commit = second;
    open(allowed).await.unwrap();
    assert_eq!(cache.stats(0), (1, 3));
    println!(
        "history_first_fill=1 real_hit=1 new_generation_fill=1 expired_denied=1 surviving_epoch_fill=1"
    );
}
