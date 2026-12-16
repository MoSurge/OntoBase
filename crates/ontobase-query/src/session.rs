use crate::{
    GraphRelation,
    federation::{FederationRegistry, GovernedTable},
    join::{FreeJoinExec, JoinContext, JoinOptions, Probe, Relation, RowStream},
    planner::{PlanScope, Planner, PlannerConfig, PreparedPlan, Template},
};
use datafusion_common::{DataFusionError, Result as DfResult};
use datafusion_execution::{
    TaskContext, memory_pool::FairSpillPool, runtime_env::RuntimeEnvBuilder,
};
use datafusion_physical_plan::{ExecutionPlan, SendableRecordBatchStream};
use futures_util::{StreamExt, TryStreamExt, stream};
use ontobase_segment::graph::GraphBudget;
use ontobase_traits::*;
use std::sync::Arc;

pub mod cache;
use cache::{CacheMode, Cached, ViewCache};
struct NativeView {
    manifest: SemanticSnapshot,
    graph: Option<Arc<ReadGraph>>,
    factory: AuthorizedPinV1,
    remaining: ReasoningBudget,
}
mod governance;
mod media_proofs;
use governance::{Domain, ReadGraph};
mod rdf;
pub use rdf::RdfQuerySession;
mod retrieval;

pub struct QueryEngine {
    views: Option<ViewCache>,
    storage: Arc<dyn StorageBackend>,
    catalog: Arc<dyn CatalogControlPlane>,
    reasoner: Arc<dyn ReasoningScheduler>,
    security: Arc<dyn SecurityEvaluator>,
    protected_security: Option<Arc<dyn SecurityEvaluator>>,
    federation: Arc<dyn FederationProvider>,
    planner: Arc<Planner>,
}

impl QueryEngine {
    pub fn new(
        storage: Arc<dyn StorageBackend>,
        catalog: Arc<dyn CatalogControlPlane>,
        reasoner: Arc<dyn ReasoningScheduler>,
        security: Arc<dyn SecurityEvaluator>,
        federation: Arc<dyn FederationProvider>,
        config: PlannerConfig,
    ) -> Result<Self> {
        Ok(Self {
            views: None,
            storage,
            catalog,
            reasoner,
            protected_security: None,
            security,
            federation,
            planner: Arc::new(Planner::new(config)?),
        })
    }
    /// Bind the host's strict provenance authorizer to RDF and authorized-domain
    /// sessions. Native global sessions retain their v0.2 authorizer.
    pub fn with_protected_security(mut self, security: Arc<dyn SecurityEvaluator>) -> Self {
        self.views = None;
        self.protected_security = Some(security);
        self
    }
    /// Pin the actual branch transaction before reading any data or grants.
    pub async fn open(
        &self,
        ctx: AuthContext,
        mode: EntailmentRead,
        graph_budget: GraphBudget,
        budget: ReasoningBudget,
    ) -> Result<QuerySession> {
        self.open_with_view(ctx, mode, graph_budget, budget, GovernanceView::Global)
            .await
    }

    /// Select the population used to evaluate conflict constraints. The
    /// default v0.2 relation retains its persisted global governance.
    pub async fn open_with_view(
        &self,
        mut ctx: AuthContext,
        mode: EntailmentRead,
        graph_budget: GraphBudget,
        budget: ReasoningBudget,
        view: GovernanceView,
    ) -> Result<QuerySession> {
        if view == GovernanceView::AuthorizedDomain {
            let started = std::time::Instant::now();
            let request = async {
                let consistency = match mode {
                    EntailmentRead::EventualSnapshot => [0, 0, 0],
                    EntailmentRead::ReadMyWrites => [1, 0, 0],
                    EntailmentRead::StrictInlineDelta {
                        max_commits,
                        max_changes,
                    } => [2, max_commits, max_changes],
                };
                let key = [
                    consistency[0],
                    consistency[1],
                    consistency[2],
                    graph_budget.max_segments,
                    graph_budget.max_nodes,
                    graph_budget.max_edges,
                ];
                let ticket = self.cache_ticket(&ctx, view, budget, key).await?;
                let cached = match ticket.as_ref() {
                    Some(t) => t.lookup::<NativeView>()?,
                    None => None,
                };
                let (manifest, pinned, graph, mut left, lease) = if let Some(hit) = cached.as_ref()
                    && let Some(graph) = &hit.graph
                {
                    // Identical numeric budget was consumed by the original successful
                    // execution. Replay all four debits, never the old wall clock.
                    (
                        hit.manifest.clone(),
                        (hit.factory.1)(budget),
                        graph.clone(),
                        hit.remaining,
                        cached.clone(),
                    )
                } else {
                    let rdf = self.open_rdf_with_view(ctx.clone(), budget, view).await?;
                    let (manifest, rows, mut left, pinned) = rdf
                        .native_domain(cached.as_ref().map(|v| (v.factory.1)(budget)))
                        .await?;
                    let factory = if ticket.is_some() && cached.is_none() {
                        pinned.authorized_pin_v1()
                    } else {
                        None
                    };
                    let n = rows.stated.len().saturating_add(rows.closure.len());
                    let weight = rows.stated.iter().chain(&rows.closure).fold(
                        16384usize
                            .saturating_add(n.saturating_mul(2048))
                            .saturating_add(factory.as_ref().map_or(0, |v| v.0)),
                        |cost, f| {
                            cost.saturating_add(f.handle.namespace.len())
                                .saturating_add(
                                    f.handle
                                        .policy_tags
                                        .iter()
                                        .map(|t| 128 + t.len())
                                        .sum::<usize>(),
                                )
                        },
                    );
                    let graph = Arc::new(ReadGraph::Domain(Box::new(Domain::new(
                        rows,
                        ctx.clone(),
                        graph_budget,
                        &mut left,
                    )?)));
                    let lease = if let Some(t) = &ticket
                        && let Some(factory) = factory
                        && started.elapsed() < budget.timeout
                    {
                        t.retain(
                            NativeView {
                                manifest: manifest.clone(),
                                factory,
                                graph: (t.mode() == CacheMode::Projection).then(|| graph.clone()),
                                remaining: ReasoningBudget {
                                    timeout: budget.timeout,
                                    ..left
                                },
                            },
                            weight,
                        )?
                    } else {
                        cached.clone()
                    };
                    (manifest, pinned, graph, left, lease)
                };
                if let Some(t) = &ticket {
                    t.check()?;
                }
                left.timeout =
                    left.timeout
                        .min(budget.timeout.checked_sub(started.elapsed()).ok_or(
                            Error::Timeout {
                                operation: "pin authorized query domain",
                                timeout: budget.timeout,
                            },
                        )?);
                Ok(QuerySession {
                    scope: PlanScope {
                        branch: manifest.branch.clone(),
                        schema: manifest.schema,
                        rules: pinned.rules(),
                    },
                    manifest,
                    planner: self.planner.clone(),
                    security: self
                        .protected_security
                        .as_ref()
                        .unwrap_or(&self.security)
                        .clone(),
                    federation: self.federation.clone(),
                    reader: Arc::new(SessionRead {
                        storage: self.storage.clone(),
                        graph,
                        view: pinned,
                        ctx,
                        budget: left,
                        _lease: lease,
                    }),
                })
            };
            tokio::runtime::Handle::try_current().map_err(|_| Error::Unsupported {
                operation: "RDF query requires a Tokio timer",
            })?;
            return tokio::time::timeout(budget.timeout, request)
                .await
                .map_err(|_| Error::Timeout {
                    operation: "pin authorized query domain",
                    timeout: budget.timeout,
                })?;
        }
        if view != GovernanceView::Global {
            return Err(Error::Unsupported {
                operation: "query governance view",
            });
        }
        let started = std::time::Instant::now();
        let pin = async {
            let mut manifest = self
                .catalog
                .read_manifest(&ctx.snapshot.branch, Some(ctx.snapshot.commit))
                .await?;
            if manifest.branch != ctx.snapshot.branch || manifest.commit > ctx.snapshot.commit {
                return Err(Error::PermissionDenied);
            }
            if !matches!(mode, EntailmentRead::EventualSnapshot)
                && manifest.commit != ctx.snapshot.commit
            {
                return Err(Error::NotEntailed {
                    requested: ctx.snapshot.commit,
                    available: Some(manifest.commit),
                });
            }
            let remaining = ReasoningBudget {
                timeout: budget.timeout.saturating_sub(started.elapsed()),
                ..budget
            };
            let view = self.reasoner.pin_query(&manifest, mode, remaining).await?;
            if view.branch() != &manifest.branch || view.schema() != manifest.schema {
                return Err(Error::PermissionDenied);
            }
            if view.epoch() != manifest.commit {
                if view.epoch() > manifest.commit
                    || !matches!(mode, EntailmentRead::EventualSnapshot)
                {
                    return Err(Error::NotEntailed {
                        requested: manifest.commit,
                        available: Some(view.epoch()),
                    });
                }
                let older = self
                    .catalog
                    .read_manifest(&ctx.snapshot.branch, Some(view.epoch()))
                    .await?;
                if older.commit != view.epoch()
                    || older.branch != manifest.branch
                    || older.schema != manifest.schema
                {
                    return Err(Error::PermissionDenied);
                }
                manifest = older;
            }
            let cp = self
                .storage
                .entailed_checkpoint(&manifest.branch, Some(manifest.commit))
                .await?
                .ok_or(Error::NotEntailed {
                    requested: manifest.commit,
                    available: None,
                })?;
            if cp.rules != view.rules()
                || cp.schema != manifest.schema
                || cp.epoch > manifest.commit
                || (cp.epoch != manifest.commit
                    && !matches!(mode, EntailmentRead::StrictInlineDelta { .. }))
            {
                return Err(Error::InvalidInput {
                    field: "entailment checkpoint",
                    reason: "snapshot and rule fingerprint must agree".into(),
                });
            }
            ctx.snapshot.commit = manifest.commit;
            if ctx.snapshot.valid_at.is_none() {
                self.security
                    .historical_grants(&ctx, &[])
                    .await?
                    .into_rows(0)?;
            }
            let scope = PlanScope {
                branch: manifest.branch.clone(),
                schema: manifest.schema,
                rules: view.rules(),
            };
            let graph = Arc::new(ReadGraph::Global(
                GraphRelation::open(
                    &*self.storage,
                    &manifest,
                    ctx.clone(),
                    self.security.clone(),
                    graph_budget,
                )
                .await?,
            ));
            Ok(QuerySession {
                scope,
                manifest,
                planner: self.planner.clone(),
                security: self.security.clone(),
                federation: self.federation.clone(),
                reader: Arc::new(SessionRead {
                    _lease: None,
                    storage: self.storage.clone(),
                    graph,
                    view,
                    ctx,
                    budget,
                }),
            })
        };
        tokio::runtime::Handle::try_current().map_err(|_| Error::Unsupported {
            operation: "query session requires a Tokio timer",
        })?;
        tokio::time::timeout(budget.timeout, pin)
            .await
            .map_err(|_| Error::Timeout {
                operation: "pin query snapshot",
                timeout: budget.timeout,
            })?
    }
}

#[derive(Debug, Copy, Clone)]
pub enum QueryRelation {
    /// Physical, authorized Stated node-to-node edges after conflict quarantine.
    Graph,
    /// Virtual L1 witnesses and authorized L2 conclusions, including literals.
    Ontology,
}

pub struct QuerySession {
    reader: Arc<SessionRead>,
    scope: PlanScope,
    manifest: SemanticSnapshot,
    planner: Arc<Planner>,
    federation: Arc<dyn FederationProvider>,
    security: Arc<dyn SecurityEvaluator>,
}

impl QuerySession {
    pub(super) fn check_cached(&self) -> Result<()> {
        self.reader.check_cached()
    }
    /// Depth admitted by the host for graph traversal on this snapshot.
    pub fn max_traversal_depth(&self) -> usize {
        self.reader.budget.max_depth
    }
    /// Stream authorized physical assertions from the pinned snapshot. The caller
    /// cannot substitute handles or triples for the storage plugin's candidates.
    pub async fn archive_stated(
        &self,
    ) -> Result<impl futures_util::Stream<Item = Result<FactRecord>> + Send + '_> {
        self.check_cached()?;
        use std::ops::Bound::Unbounded;
        let read = &self.reader;
        if read.ctx.snapshot.valid_at.is_some() {
            return Err(Error::InvalidInput {
                field: "lake snapshot",
                reason: "requires complete authorized history".into(),
            });
        }
        if let ReadGraph::Domain(domain) = &*read.graph {
            return Ok(stream::iter(domain.stated().iter().cloned().map(Ok)).boxed());
        }
        read.storage
            .check_stated_snapshot_readonly(&read.ctx.snapshot)
            .await?;
        let raw = read
            .storage
            .scan_spo(
                SpoRange {
                    start: Unbounded,
                    end: Unbounded,
                },
                read.ctx.snapshot.clone(),
            )
            .await?;
        let mut visits = 0usize;
        let started = std::time::Instant::now();
        Ok(raw
            .map(move |record| {
                visits = visits.saturating_add(1);
                if visits > read.budget.max_candidates {
                    return Err(Error::ReasoningBudget {
                        epoch: read.ctx.snapshot.commit,
                        stratum: None,
                        rule: None,
                        resource: "archive scan",
                        used: read.budget.max_candidates.saturating_add(1),
                        limit: read.budget.max_candidates,
                    });
                }
                if started.elapsed() >= read.budget.timeout {
                    return Err(Error::Timeout {
                        operation: "archive scan",
                        timeout: read.budget.timeout,
                    });
                }
                record
            })
            .and_then(move |record| async move {
                let row = record.fact;
                let intervals = self.archive_intervals(&row).await?;
                Ok(stream::iter(intervals.into_iter().map(move |valid| {
                    Ok(FactRecord {
                        valid,
                        ..row.clone()
                    })
                })))
            })
            .try_flatten()
            .boxed())
    }
    async fn archive_intervals(&self, row: &FactRecord) -> Result<Vec<ValidInterval>> {
        let read = &self.reader;
        if read.ctx.snapshot.valid_at.is_some()
            || row.handle.kind != FactKind::Stated
            || !read.graph.endpoints_visible(row)?
        {
            return Ok(Vec::new());
        }
        let grants = read
            .graph
            .historical_grants(&read.ctx, std::slice::from_ref(row))
            .await?
            .into_rows(1)?
            .remove(0);
        if grants.is_empty() {
            return Ok(Vec::new());
        }
        let (ranges, _) = read.view.govern(row, None, read.budget)?;
        Ok(ValidInterval::intersect_unions(&grants, &ranges))
    }
    /// Point-in-time aliases. Every equality hop and member assertion must
    /// survive both endpoint grants before the reader can traverse the path.
    pub async fn alias_facts(&self, subject: NodeId) -> Result<Vec<AliasFact>> {
        self.check_cached()?;
        let read = &self.reader;
        tokio::time::timeout(
            read.budget.timeout,
            read.view
                .alias_facts(&read.ctx, subject, &*read.graph, read.budget),
        )
        .await
        .map_err(|_| Error::Timeout {
            operation: "pinned alias facts",
            timeout: read.budget.timeout,
        })?
    }
    pub async fn explain(
        &self,
        goal: ReasoningTriple,
        options: ExplainOptions,
    ) -> Result<Option<SnapshotExplanation>> {
        self.check_cached()?;
        let read = &self.reader;
        tokio::time::timeout(
            read.budget.timeout,
            read.view
                .explain(&read.ctx, goal, options, &*read.graph, read.budget),
        )
        .await
        .map_err(|_| Error::Timeout {
            operation: "pinned graph explanation",
            timeout: read.budget.timeout,
        })?
    }
    /// Read the authorized L1/L2 closure without exposing physical work counters.
    pub async fn conclusions(
        &self,
        declared: &std::collections::BTreeSet<PredId>,
        all: bool,
        budget: ReasoningBudget,
    ) -> Result<Vec<FactRecord>> {
        self.check_cached()?;
        let reader = &self.reader;
        let budget = ReasoningBudget {
            max_candidates: budget.max_candidates.min(reader.budget.max_candidates),
            max_derived: budget.max_derived.min(reader.budget.max_derived),
            max_depth: budget.max_depth.min(reader.budget.max_depth),
            max_bytes: budget.max_bytes.min(reader.budget.max_bytes),
            timeout: budget.timeout.min(reader.budget.timeout),
        };
        tokio::time::timeout(
            budget.timeout,
            reader
                .view
                .closure_rows(&reader.ctx, declared, all, &*reader.graph, budget),
        )
        .await
        .map_err(|_| Error::Timeout {
            operation: "read authorized closure",
            timeout: budget.timeout,
        })?
    }
    pub fn catalog_program(&self) -> Option<[u8; 32]> {
        self.reader
            .view
            .catalog_program()
            .then(|| self.reader.view.rules())
    }
    pub fn schema_epoch(&self) -> SchemaEpoch {
        self.manifest.schema
    }

    pub fn context(&self) -> &AuthContext {
        &self.reader.ctx
    }
    pub fn prepare(&self, template: &Template, estimates: &[u64]) -> Result<PreparedPlan> {
        self.planner.prepare(&self.scope, template, estimates)
    }
    pub fn prepare_with_cancel(
        &self,
        template: &Template,
        estimates: &[u64],
        cancel: &Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<PreparedPlan> {
        self.planner
            .prepare_with_cancel(&self.scope, template, estimates, Some(cancel))
    }
    pub fn physical(
        &self,
        plan: &PreparedPlan,
        parameters: &[EncodedValue],
        relation: QueryRelation,
        options: JoinOptions,
    ) -> DfResult<Arc<FreeJoinExec>> {
        self.check_cached()
            .map_err(|e| DataFusionError::External(Box::new(e)))?;
        if plan.scope() != &self.scope {
            return Err(DataFusionError::Plan(
                "incompatible branch, schema or rules".into(),
            ));
        }
        let atoms = plan
            .bind(parameters)
            .map_err(|e| DataFusionError::External(Box::new(e)))?;
        let source = Arc::new(SessionRelation {
            read: self.reader.clone(),
            relation,
        });
        Ok(Arc::new(FreeJoinExec::try_new(atoms, source, options)?))
    }
    /// Execute with an isolated DataFusion pool and return a backpressured stream.
    pub fn execute(
        &self,
        plan: &PreparedPlan,
        parameters: &[EncodedValue],
        relation: QueryRelation,
        options: JoinOptions,
    ) -> DfResult<SendableRecordBatchStream> {
        let runtime = RuntimeEnvBuilder::new()
            .with_memory_pool(Arc::new(FairSpillPool::new(options.max_bytes)))
            .build_arc()?;
        self.physical(plan, parameters, relation, options)?
            .execute(0, Arc::new(TaskContext::default().with_runtime(runtime)))
    }
    pub async fn resolve_table(
        &self,
        registry: &FederationRegistry,
        mapping: &VirtualMappingId,
    ) -> Result<Arc<GovernedTable>> {
        self.check_cached()?;
        registry
            .resolve(
                &*self.federation,
                self.security.clone(),
                &self.manifest,
                self.context(),
                mapping,
            )
            .await
    }
}

struct SessionRead {
    _lease: Option<Arc<Cached<NativeView>>>,
    storage: Arc<dyn StorageBackend>,
    graph: Arc<ReadGraph>,
    view: Arc<dyn QueryEntailment>,
    ctx: AuthContext,
    budget: ReasoningBudget,
}

struct SessionRelation {
    read: Arc<SessionRead>,
    relation: QueryRelation,
}

impl SessionRead {
    fn check_cached(&self) -> Result<()> {
        if let Some(lease) = &self._lease {
            lease.check()?;
        }
        Ok(())
    }
    fn budget(&self, limits: &JoinContext) -> ReasoningBudget {
        ReasoningBudget {
            max_candidates: self.budget.max_candidates.min(limits.remaining_visits()),
            max_bytes: self.budget.max_bytes.min(limits.remaining_bytes()),
            timeout: self.budget.timeout.min(limits.remaining_time()),
            ..self.budget
        }
    }
}
#[async_trait]
impl Relation for SessionRelation {
    fn estimate(&self, probe: Probe) -> Option<usize> {
        match (&*self.read.graph, self.relation) {
            (ReadGraph::Global(g), QueryRelation::Graph) => g.estimate(probe),
            _ => None,
        }
    }
    async fn scan(&self, p: Probe, limits: &JoinContext) -> Result<RowStream> {
        self.read.check_cached()?;
        let read = self.read.clone();
        let limits = limits.clone();
        let graph = match &*read.graph {
            ReadGraph::Domain(d) => return d.scan(self.relation, p, &limits),
            ReadGraph::Global(g) => g,
        };
        match self.relation {
            QueryRelation::Graph => {
                let input = graph.scan(p, &limits).await?;
                let rows = input
                    .and_then(move |row| {
                        let read = read.clone();
                        let limits = limits.clone();
                        async move {
                            // The original source start identifies the quarantine slot.
                            let (ranges, visits) = read.view.govern(
                                &row,
                                read.ctx.snapshot.valid_at,
                                read.budget(&limits),
                            )?;
                            limits.visit(visits)?;
                            let grants = match read.ctx.snapshot.valid_at {
                                Some(t) => vec![ValidInterval::at(t)],
                                None => read
                                    .graph
                                    .historical_grants(&read.ctx, std::slice::from_ref(&row))
                                    .await?
                                    .into_rows(1)?
                                    .remove(0),
                            };
                            limits.visit(grants.len())?;
                            let held = limits.reserve(
                                (ranges.len().saturating_add(grants.len()))
                                    .saturating_mul(2 * size_of::<ValidInterval>()),
                            )?;
                            let visible = ValidInterval::intersect_unions(&ranges, &grants);
                            Ok::<_, Error>(stream::iter(visible.into_iter().map(move |valid| {
                                let _hold = &held;
                                Ok(FactRecord {
                                    valid,
                                    ..row.clone()
                                })
                            })))
                        }
                    })
                    .try_flatten();
                Ok(Box::pin(rows))
            }
            QueryRelation::Ontology => {
                let q = L1Query {
                    subject: p.subject,
                    predicate: p.predicate,
                    object: p.object,
                };
                let result = read
                    .view
                    .scan(&read.ctx, q, &*read.graph, read.budget(&limits))
                    .await?;
                limits.visit(result.visits)?;
                let mut facts = result.facts;
                let held =
                    limits.reserve(facts.capacity().saturating_mul(size_of::<FactRecord>()))?;
                facts.sort_unstable_by_key(|r| (r.subject, r.object, r.valid.start(), r.handle.id));
                Ok(Box::pin(
                    stream::iter(facts)
                        .map(move |row| {
                            let _hold = &held;
                            read.graph
                                .endpoints_visible(&row)
                                .map(|ok| ok.then_some(row))
                        })
                        .try_filter_map(|row| std::future::ready(Ok(row))),
                ))
            }
        }
    }
}
