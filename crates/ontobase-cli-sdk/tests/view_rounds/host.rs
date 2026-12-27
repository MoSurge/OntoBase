//! Compare the public host entry points with Embedded on the same persisted history.
use super::*;
use ontobase_cli_sdk::interop::{
    InteropError, SparqlExecutionOptions, export_rdf_on_host_with_view, sparql_on_host,
    sparql_on_host_with_options, sparql_with_options,
};
use ontobase_query::CacheMode;
use ontobase_reasoner::ReasoningSession;
use ontobase_runtime::{OntoBase, OntoBaseBuilder};
use ontobase_storage_local::LocalStorage;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

const DOMAIN: GovernanceView = GovernanceView::AuthorizedDomain;

struct Policy {
    branch: BranchName,
    denied: AtomicBool,
}
#[async_trait]
impl SecurityEvaluator for Policy {
    async fn authorize_rdf_scope(&self, ctx: &AuthContext) -> Result<()> {
        if ctx.snapshot.branch != self.branch || self.denied.load(Ordering::Acquire) {
            return Err(Error::PermissionDenied);
        }
        Ok(())
    }
    async fn memory_access_domain(&self, _: &AuthContext) -> Result<Option<Bytes>> {
        Ok(Some(Bytes::from_static(b"host-test")))
    }
    async fn filter_facts(&self, ctx: &AuthContext, facts: &[FactHandle]) -> Result<RoaringBitmap> {
        Ok(facts
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                f.tenant == self.branch.tenant
                    && f.namespace == ctx.namespace
                    && f.policy_tags.is_subset(&ctx.policy_tags)
            })
            .map(|(i, _)| i as u32)
            .collect())
    }
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Ok(Default::default())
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

async fn independent_host(path: &Path, head: CommitEpoch) -> (OntoBase, Arc<Policy>) {
    let store = Arc::new(LocalStorage::open(path, []).unwrap());
    let branch = store.ensure_main(TENANT).unwrap();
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
    let policy = Arc::new(Policy {
        branch,
        denied: false.into(),
    });
    let host = OntoBaseBuilder {
        storage: store.clone(),
        catalog: store,
        reasoner,
        security: policy.clone(),
        action_runtime: policy.clone(),
        federation: policy.clone(),
    }
    .build();
    (host, policy)
}

#[test]
fn both_views_match_embedded_queries_and_rdf() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let [first, _, head] = seed(dir.path(), false).await;
            let db = Embedded::open(dir.path(), TENANT, "main").await.unwrap();
            let ctx = db
                .context("reader", "public", Some(first), Some(TimestampNs(2)))
                .await
                .unwrap();
            let mut expected = Vec::new();
            let limit = ReasoningBudget::default();
            let execution = SparqlExecutionOptions::default();
            for view in [GovernanceView::Global, DOMAIN] {
                let mut responses = Vec::new();
                for q in QUERIES {
                    responses.push(
                        sparql_with_options(&db, ctx.clone(), q, limit, view, execution)
                            .await
                            .unwrap(),
                    );
                }
                let rdf = export_rdf_bounded_with_view(
                    &db,
                    ctx.clone(),
                    Format::NTriples,
                    true,
                    limit,
                    view,
                )
                .await
                .unwrap();
                expected.push((view, responses, rdf));
            }
            let mut other = ctx.clone();
            other.snapshot.branch.name = "other".into();
            assert!(matches!(
                sparql_with_options(&db, other.clone(), QUERIES[0], limit, DOMAIN, execution).await,
                Err(InteropError::Engine(Error::PermissionDenied))
            ));
            assert!(matches!(
                export_rdf_bounded_with_view(
                    &db,
                    other.clone(),
                    Format::NTriples,
                    true,
                    limit,
                    DOMAIN
                )
                .await,
                Err(InteropError::Engine(Error::PermissionDenied))
            ));
            drop(db);
            let (host, _) = independent_host(dir.path(), head).await;
            assert!(matches!(
                sparql_on_host(&host, other, QUERIES[0]).await,
                Err(InteropError::Engine(Error::PermissionDenied))
            ));
            for (view, responses, rdf) in expected {
                for (q, response) in QUERIES.into_iter().zip(responses) {
                    let actual =
                        sparql_on_host_with_options(&host, ctx.clone(), q, limit, view, execution)
                            .await
                            .unwrap();
                    assert_eq!(actual, response, "{view:?}: {q}");
                    if view == GovernanceView::Global {
                        assert_eq!(sparql_on_host(&host, ctx.clone(), q).await.unwrap(), actual);
                    }
                }
                let actual = export_rdf_on_host_with_view(
                    &host,
                    ctx.clone(),
                    Format::NTriples,
                    true,
                    limit,
                    view,
                )
                .await
                .unwrap();
                assert_eq!(actual, rdf);
            }
        });
}

#[test]
fn point_cache_rechecks_scope_deadline_and_generation() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let [_, _, head] = seed(dir.path(), false).await;
            let (host, policy) = independent_host(dir.path(), head).await;
            let ctx = AuthContext {
                snapshot: SnapshotView {
                    branch: policy.branch.clone(),
                    commit: head,
                    valid_at: Some(TimestampNs(2)),
                },
                principal: "reader".into(),
                namespace: "public".into(),
                policy_tags: Default::default(),
            };
            let clock = Arc::new(AtomicU64::new(1));
            let register = || {
                host.enable_view_cache(0, &ctx, CacheMode::Projection, clock.clone())
                    .unwrap();
            };
            let ask = |timeout| {
                sparql_on_host_with_options(
                    &host,
                    ctx.clone(),
                    QUERIES[3],
                    Default::default(),
                    DOMAIN,
                    SparqlExecutionOptions { timeout },
                )
            };
            let normal = Duration::from_secs(10);
            let control = ask(normal).await.unwrap();
            assert_eq!(control["value"], true);
            assert_eq!(host.view_cache_stats(0), (0, 0));
            register();
            assert_eq!(control, ask(normal).await.unwrap());
            assert_eq!(host.view_cache_stats(0), (0, 1));
            assert_eq!(control, ask(normal).await.unwrap());
            assert_eq!(host.view_cache_stats(0), (1, 1));

            policy.denied.store(true, Ordering::Release);
            assert!(matches!(
                ask(normal).await,
                Err(InteropError::Engine(Error::PermissionDenied))
            ));
            assert!(matches!(
                export_rdf_on_host_with_view(
                    &host, ctx.clone(), Format::NTriples, false, Default::default(), DOMAIN,
                ).await,
                Err(InteropError::Engine(Error::PermissionDenied))
            ));
            assert_eq!(host.view_cache_stats(0), (1, 1));
            policy.denied.store(false, Ordering::Release);
            for timeout in [Duration::ZERO, Duration::from_secs(61)] {
                assert!(matches!(ask(timeout).await, Err(InteropError::Rdf(_))));
            }
            let short = Duration::from_nanos(1);
            assert!(matches!(
                ask(short).await,
                Err(InteropError::Engine(Error::Timeout { operation: "SPARQL", timeout })) if timeout == short
            ));
            let before = host.view_cache_stats(0);
            clock.fetch_add(1, Ordering::AcqRel);
            assert_eq!(control, ask(normal).await.unwrap());
            assert_eq!(before, host.view_cache_stats(0));
            register();
            assert_eq!(control, ask(normal).await.unwrap());
            assert_eq!(host.view_cache_stats(0), (0, 1));
            host.disable_view_cache(0);
            assert_eq!(control, ask(normal).await.unwrap());
            assert_eq!(host.view_cache_stats(0), (0, 0));
        });
}
