//! Downstream plugins that enforce deployment scope before entering the shared engines.
use ontobase_kbox::KBox;
use ontobase_reasoner::ReasoningSession;
use ontobase_traits::*;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

pub(super) struct ScopedScheduler {
    branch: BranchName,
    inner: Arc<ReasoningSession>,
    calls: AtomicUsize,
    queries: AtomicUsize,
    simulations: AtomicUsize,
    pub(super) interrupt_submit: std::sync::atomic::AtomicBool,
}

impl ScopedScheduler {
    pub fn new(branch: BranchName, inner: Arc<ReasoningSession>) -> Self {
        Self {
            branch,
            inner,
            calls: AtomicUsize::default(),
            queries: AtomicUsize::default(),
            simulations: AtomicUsize::default(),
            interrupt_submit: Default::default(),
        }
    }
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
    pub fn query_calls(&self) -> usize {
        self.queries.load(Ordering::Relaxed)
    }
    pub fn what_if_calls(&self) -> usize {
        self.simulations.load(Ordering::Relaxed)
    }

    fn accept(&self, branch: &BranchName) -> Result<()> {
        if branch != &self.branch {
            return Err(Error::PermissionDenied);
        }
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

#[async_trait]
impl ReasoningScheduler for ScopedScheduler {
    async fn pin_query(
        &self,
        manifest: &SemanticSnapshot,
        mode: EntailmentRead,
        budget: ReasoningBudget,
    ) -> Result<Arc<dyn QueryEntailment>> {
        self.accept(&manifest.branch)?;
        self.queries.fetch_add(1, Ordering::Relaxed);
        let view = self.inner.pin_query(manifest, mode, budget).await?;
        if view.branch() != &self.branch
            || view.epoch() > manifest.commit
            || view.schema() != manifest.schema
        {
            return Err(Error::PermissionDenied);
        }
        Ok(view)
    }
    async fn what_if(
        &self,
        ctx: &AuthContext,
        req: SandboxRequest,
        sec: &dyn SecurityEvaluator,
    ) -> Result<SandboxOutcome> {
        self.accept(&ctx.snapshot.branch)?;
        self.simulations.fetch_add(1, Ordering::Relaxed);
        self.inner.what_if(ctx, req, sec).await
    }
    async fn what_if_with_texts(
        &self,
        ctx: &AuthContext,
        request: SandboxRequest,
        texts: &std::collections::BTreeMap<u64, String>,
        sec: &dyn SecurityEvaluator,
    ) -> Result<SandboxEvidence> {
        self.accept(&ctx.snapshot.branch)?;
        self.simulations.fetch_add(1, Ordering::Relaxed);
        self.inner
            .what_if_with_texts(ctx, request, texts, sec)
            .await
    }
    async fn conflicts(
        &self,
        ctx: &AuthContext,
        sec: &dyn SecurityEvaluator,
    ) -> Result<Vec<ConflictRecord>> {
        self.accept(&ctx.snapshot.branch)?;
        self.inner.conflicts(ctx, sec).await
    }
    async fn alias_facts(
        &self,
        ctx: &AuthContext,
        node: NodeId,
        sec: &dyn SecurityEvaluator,
    ) -> Result<Vec<AliasFact>> {
        self.accept(&ctx.snapshot.branch)?;
        self.inner.alias_facts(ctx, node, sec).await
    }
    async fn explain_reasoning(
        &self,
        ctx: &AuthContext,
        goal: ReasoningTriple,
        opts: ExplainOptions,
        sec: &dyn SecurityEvaluator,
    ) -> Result<Option<SnapshotExplanation>> {
        self.accept(&ctx.snapshot.branch)?;
        self.inner.explain_reasoning(ctx, goal, opts, sec).await
    }
    async fn submit_committed(&self, branch: &BranchName, epoch: CommitEpoch) -> Result<()> {
        self.accept(branch)?;
        if self.interrupt_submit.swap(false, Ordering::AcqRel) {
            return Err(Error::Cancelled {
                operation: "injected notification loss",
            });
        }
        self.inner.submit_committed(branch, epoch).await
    }
    async fn submit_delta(&self, epoch: CommitEpoch, delta: FactDeltaBatch) -> Result<()> {
        self.inner.submit_delta(epoch, delta).await
    }
    async fn wait_entailed(&self, epoch: CommitEpoch, timeout: Duration) -> Result<CommitEpoch> {
        self.inner.wait_entailed(epoch, timeout).await
    }
    async fn explain_fact(&self, id: FactId, exact_wmc: bool) -> Result<DerivationProofDag> {
        self.inner.explain_fact(id, exact_wmc).await
    }
}

pub(super) struct ScopedActions {
    branch: BranchName,
    principal: Arc<str>,
    inner: Arc<KBox>,
    calls: AtomicUsize,
}

impl ScopedActions {
    pub fn new(branch: BranchName, principal: Arc<str>, inner: Arc<KBox>) -> Self {
        Self {
            branch,
            principal,
            inner,
            calls: AtomicUsize::default(),
        }
    }
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl ActionRuntime for ScopedActions {
    async fn invoke_controlled(
        &self,
        req: ActionInvocation,
        ctx: &AuthContext,
        control: ActionControl,
    ) -> Result<ActionOutcome> {
        if ctx.snapshot.branch != self.branch || ctx.principal != self.principal {
            return Err(Error::PermissionDenied);
        }
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.inner.invoke_controlled(req, ctx, control).await
    }
    async fn invoke(&self, req: ActionInvocation, ctx: &AuthContext) -> Result<ActionOutcome> {
        if ctx.snapshot.branch != self.branch || ctx.principal != self.principal {
            return Err(Error::PermissionDenied);
        }
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.inner.invoke(req, ctx).await
    }
}
