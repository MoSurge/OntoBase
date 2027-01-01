//! Composition root for an OntoBase instance. Applications supply all six plugins.
#![forbid(unsafe_code)]

mod action_context;
pub mod catalog_ops;
mod evidence;
pub mod extraction;
pub mod grounding;
mod lake;
pub use lake::{LakeFiles, PinnedLakeArchive};
pub mod memory;
pub mod memory_stream;
pub use action_context::ActionContext;

use std::sync::Arc;

use ontobase_segment::{
    Direction,
    graph::{GraphBudget, SnapshotGraph},
    text::TextAnalyzerRegistry,
};
use ontobase_traits::{
    ActionGateDecision, ActionInvocation, ActionOutcome, ActionRuntime, AuthContext,
    CatalogControlPlane, Error, FactRecord, FederationProvider, NodeId, ReasoningScheduler, Result,
    SecurityEvaluator, StorageBackend,
};

/// Named, required inputs let the compiler check that every plugin was supplied.
#[derive(Clone)]
pub struct OntoBaseBuilder {
    pub storage: Arc<dyn StorageBackend>,
    pub catalog: Arc<dyn CatalogControlPlane>,
    pub reasoner: Arc<dyn ReasoningScheduler>,
    pub security: Arc<dyn SecurityEvaluator>,
    pub action_runtime: Arc<dyn ActionRuntime>,
    pub federation: Arc<dyn FederationProvider>,
}

impl OntoBaseBuilder {
    pub fn build(self) -> OntoBase {
        self.build_with_text_analyzers(Arc::new(TextAnalyzerRegistry::default()))
    }

    /// Pin the same analyzer factories for searches and source authorization.
    pub fn build_with_text_analyzers(mut self, analyzers: Arc<TextAnalyzerRegistry>) -> OntoBase {
        let protected_security = extraction::protected_source_security_with_analyzers(
            self.storage.clone(),
            self.catalog.clone(),
            self.security.clone(),
            analyzers.clone(),
        );
        self.security = extraction::source_security_with_analyzers(
            self.storage.clone(),
            self.catalog.clone(),
            self.security,
            analyzers.clone(),
        );
        OntoBase {
            plugins: self,
            analyzers,
            protected_security,
            lake_bytes: Arc::default(),
            views: Default::default(),
        }
    }
}

#[derive(Clone)]
pub struct OntoBase {
    plugins: OntoBaseBuilder,
    analyzers: Arc<TextAnalyzerRegistry>,
    protected_security: Arc<dyn SecurityEvaluator>,
    lake_bytes: Arc<std::sync::atomic::AtomicU64>,
    views: ontobase_query::ViewCache,
}

/// A reasoning failure leaves the already committed source available for retry.
#[derive(Debug)]
pub struct ReasonedCommit {
    pub source: ontobase_traits::CommitEpoch,
    pub entailment: Result<()>,
}

impl OntoBase {
    /// Registry shared by this host and both source security evaluators.
    pub fn text_analyzers(&self) -> &Arc<TextAnalyzerRegistry> {
        &self.analyzers
    }

    /// Reserve one private cache partition. Only a trusted host that invalidates
    /// the generation on every change to the authorization contract may opt in.
    pub fn enable_view_cache(
        &self,
        slot: usize,
        ctx: &AuthContext,
        mode: ontobase_query::CacheMode,
        generation: Arc<std::sync::atomic::AtomicU64>,
    ) -> Result<()> {
        self.views.register(slot, ctx, mode, generation)
    }
    /// Drop the partition and invalidate any in-flight fills.
    pub fn disable_view_cache(&self, slot: usize) {
        self.views.unregister(slot);
    }
    /// Host instrumentation only. Never return these counters over a query API.
    pub fn view_cache_stats(&self, slot: usize) -> (u64, u64) {
        self.views.stats(slot)
    }
    /// A reusable compiler and session factory over this instance's plugins.
    pub fn query_engine(
        &self,
        config: ontobase_query::planner::PlannerConfig,
    ) -> Result<ontobase_query::QueryEngine> {
        let p = &self.plugins;
        Ok(ontobase_query::QueryEngine::new(
            p.storage.clone(),
            p.catalog.clone(),
            p.reasoner.clone(),
            p.security.clone(),
            p.federation.clone(),
            config,
        )?
        .with_protected_security(self.protected_security.clone())
        .with_view_cache(self.views.clone()))
    }
    /// Read the authorized _sys_conflicts relation at one business instant.
    pub async fn conflicts(
        &self,
        ctx: &AuthContext,
    ) -> Result<Vec<ontobase_traits::ConflictRecord>> {
        self.reasoner().conflicts(ctx, self.security()).await
    }

    /// Resolve an alias through authorized equality edges.
    pub async fn alias_facts(
        &self,
        ctx: &AuthContext,
        subject: ontobase_traits::NodeId,
    ) -> Result<Vec<ontobase_traits::AliasFact>> {
        self.reasoner()
            .alias_facts(ctx, subject, self.security())
            .await
    }

    /// Evaluate an isolated overlay at the requested source snapshot.
    pub async fn what_if(
        &self,
        ctx: &AuthContext,
        request: ontobase_traits::SandboxRequest,
    ) -> Result<ontobase_traits::SandboxOutcome> {
        self.reasoner().what_if(ctx, request, self.security()).await
    }

    pub async fn explain_reasoning(
        &self,
        ctx: &AuthContext,
        goal: ontobase_traits::ReasoningTriple,
        options: ontobase_traits::ExplainOptions,
    ) -> Result<Option<ontobase_traits::SnapshotExplanation>> {
        self.reasoner()
            .explain_reasoning(ctx, goal, options, self.security())
            .await
    }
    pub async fn apply_and_entail(
        &self,
        writes: ontobase_traits::WriteBatch,
        opts: ontobase_traits::WriteOptions,
    ) -> Result<ReasonedCommit> {
        let branch = opts.branch.clone();
        let source = self.storage().apply_batch(writes, opts).await?;
        let entailment = self.reasoner().submit_committed(&branch, source).await;
        Ok(ReasonedCommit { source, entailment })
    }
    /// Traverse one hop using the same authorization and transaction snapshot for every segment and hot edge.
    pub async fn neighbors(
        &self,
        ctx: &AuthContext,
        focus: NodeId,
        direction: Direction,
        budget: GraphBudget,
    ) -> Result<Vec<FactRecord>> {
        let graph =
            SnapshotGraph::open(self.storage(), self.catalog(), ctx.snapshot.clone(), budget)
                .await?;
        graph
            .authorized_neighbors(focus, direction, ctx, self.security())
            .await
    }
    pub fn storage(&self) -> &dyn StorageBackend {
        self.plugins.storage.as_ref()
    }

    pub fn catalog(&self) -> &dyn CatalogControlPlane {
        self.plugins.catalog.as_ref()
    }

    pub fn reasoner(&self) -> &dyn ReasoningScheduler {
        self.plugins.reasoner.as_ref()
    }

    pub fn security(&self) -> &dyn SecurityEvaluator {
        self.plugins.security.as_ref()
    }

    /// Evidence-aware authorization for the v0.3 RDF and authorized-domain interfaces.
    pub fn protected_security(&self) -> &dyn SecurityEvaluator {
        self.protected_security.as_ref()
    }

    pub fn federation(&self) -> &dyn FederationProvider {
        self.plugins.federation.as_ref()
    }

    /// Only a trusted host adapter possessing the configured issuer can supply the decision.
    pub async fn resume_approved(
        &self,
        decision: &ontobase_traits::TrustedApproval,
        ctx: &AuthContext,
        control: ontobase_traits::ActionControl,
    ) -> Result<ActionOutcome> {
        self.plugins
            .action_runtime
            .resume_approved(decision, ctx, control)
            .await
    }

    /// Evaluate the plugin policy and the mandatory taint floor before dispatch.
    pub async fn invoke(&self, req: ActionInvocation, ctx: &AuthContext) -> Result<ActionOutcome> {
        self.dispatch(req, ctx, None).await
    }

    async fn dispatch(
        &self,
        req: ActionInvocation,
        ctx: &AuthContext,
        control: Option<ontobase_traits::ActionControl>,
    ) -> Result<ActionOutcome> {
        if let Some(control) = &control {
            control.check()?;
        }
        let decision = self
            .plugins
            .security
            .evaluate_action_escalation(req.action(), req.taint());
        match decision.enforce(req.action().risk, req.taint()) {
            ActionGateDecision::Allow => match control {
                Some(control) => {
                    self.plugins
                        .action_runtime
                        .invoke_controlled(req, ctx, control)
                        .await
                }
                None => self.plugins.action_runtime.invoke(req, ctx).await,
            },
            ActionGateDecision::HitlApprovalRequired => Ok(ActionOutcome::ApprovalRequired),
            // Deny also covers decisions introduced by newer policy plugins.
            _ => Err(Error::PermissionDenied),
        }
    }
}
