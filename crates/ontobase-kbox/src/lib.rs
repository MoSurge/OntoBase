//! Deterministic action execution for OntoBase.
#![forbid(unsafe_code)]

mod abi;
mod approval;
mod effects;
mod machine;

pub use abi::{CandidateEffect, encode_candidate};
use ontobase_metamodel::{
    HierarchyBudget, OntologyDefinition,
    validation::{ValidationBudget, ValidationError, check_action_preconditions},
};
use ontobase_segment::graph::{AuthorizedGraph, GraphBudget, SnapshotGraph};
use ontobase_traits::*;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use thiserror::Error as ThisError;

/// Stable guest failure classes. Engine-specific backtraces never cross the
/// plugin boundary. Cancellation and deadlines use the shared action errors.
#[derive(Debug, Clone, Copy, Eq, PartialEq, ThisError)]
#[error("action sandbox: {self:?}")]
#[non_exhaustive]
pub enum SandboxFault {
    Engine,
    Module,
    Abi,
    Input,
    Output,
    Memory,
    Table,
    Stack,
    Fuel,
    Work,
    Trap,
    /// Global integrity check failed. Its detailed diagnostics may identify
    /// an incident focus or a relationship outside the caller's read grants.
    Constraint,
}
impl From<SandboxFault> for Error {
    fn from(fault: SandboxFault) -> Self {
        Error::Backend {
            operation: "action sandbox",
            source: Box::new(fault),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct KBoxLimits {
    pub timeout: Duration,
    pub fuel: u64,
    pub memory_bytes: usize,
    pub stack_bytes: usize,
    pub table_elements: usize,
    pub input_bytes: usize,
    pub output_bytes: usize,
    pub max_effects: usize,
    pub max_history_rows: usize,
    pub module_bytes: usize,
    pub modules: usize,
    pub validation: ValidationBudget,
    pub graph: GraphBudget,
}
impl Default for KBoxLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(2),
            fuel: 1_000_000,
            memory_bytes: 4 * 1024 * 1024,
            stack_bytes: 128 * 1024,
            table_elements: 256,
            input_bytes: 256 * 1024,
            output_bytes: 256 * 1024,
            max_effects: 1024,
            max_history_rows: 65_536,
            module_bytes: 4 * 1024 * 1024,
            modules: 256,
            validation: ValidationBudget::default(),
            graph: GraphBudget {
                max_segments: 8,
                max_nodes: 100_000,
                max_edges: 1_000_000,
            },
        }
    }
}

pub struct KBox {
    approvals: approval::PendingActions,
    storage: Arc<dyn StorageBackend>,
    catalog: Arc<dyn CatalogControlPlane>,
    security: Arc<dyn SecurityEvaluator>,
    limits: KBoxLimits,
    machine: machine::Machine,
    commits: AtomicU64,
}
struct PinnedEvidence {
    graph: Arc<SnapshotGraph>,
    grants: AuthorizedGraph,
}
#[async_trait]
impl QueryEvidence for PinnedEvidence {
    async fn allowed(&self, ctx: &AuthContext, rows: &[FactRecord]) -> Result<RoaringBitmap> {
        self.graph.allowed_evidence(&self.grants, ctx, rows).await
    }
}

/// Internal host composition can advance entailment to the exact durable source
/// epoch, including when storage returns an earlier idempotency receipt.
pub enum ActionDecision {
    ApprovalRequired,
    Committed(ActionReceipt),
}
impl From<ActionDecision> for ActionOutcome {
    fn from(decision: ActionDecision) -> Self {
        match decision {
            ActionDecision::ApprovalRequired => Self::ApprovalRequired,
            ActionDecision::Committed(receipt) => Self::Completed(receipt.output.as_ref().into()),
        }
    }
}
enum Prepared {
    Return(ActionDecision),
    Commit(Box<ActionCommit>),
}

impl KBox {
    pub fn new(
        storage: Arc<dyn StorageBackend>,
        catalog: Arc<dyn CatalogControlPlane>,
        security: Arc<dyn SecurityEvaluator>,
        limits: KBoxLimits,
    ) -> Result<Self> {
        Ok(Self {
            approvals: Default::default(),
            storage,
            catalog,
            security,
            limits,
            machine: machine::Machine::new(limits)?,
            commits: AtomicU64::new(0),
        })
    }
    /// Compile and content-address a deployment module. No guest API exposes this path.
    pub fn install_module(&self, bytes: &[u8]) -> Result<[u8; 32]> {
        self.machine.install(bytes)
    }
    pub fn guest_calls(&self) -> u64 {
        self.machine.calls.load(Ordering::Relaxed)
    }
    /// Number of calls crossing the atomic storage submission boundary, including CAS failures.
    pub fn commit_attempts(&self) -> u64 {
        self.commits.load(Ordering::Relaxed)
    }

    fn approval(&self, spec: &ActionSpec, taint: TrustTier) -> Result<bool> {
        match self
            .security
            .evaluate_action_escalation(spec, taint)
            .enforce(spec.risk, taint)
        {
            ActionGateDecision::Allow => Ok(false),
            ActionGateDecision::HitlApprovalRequired => Ok(true),
            _ => Err(Error::PermissionDenied),
        }
    }

    /// First eight input bytes are the canonical focus NodeId. The remaining
    /// bytes are the action's opaque arguments under the pinned schema.
    pub async fn invoke_controlled(
        &self,
        req: ActionInvocation,
        ctx: &AuthContext,
        control: ActionControl,
    ) -> Result<ActionOutcome> {
        self.invoke_receipted(req, ctx, Some(control))
            .await
            .map(Into::into)
    }
    pub async fn invoke_receipted(
        &self,
        req: ActionInvocation,
        ctx: &AuthContext,
        control: Option<ActionControl>,
    ) -> Result<ActionDecision> {
        self.execute_request(req, ctx, control, None).await
    }

    async fn execute_request(
        &self,
        req: ActionInvocation,
        ctx: &AuthContext,
        control: Option<ActionControl>,
        approval: Option<&approval::Pending>,
    ) -> Result<ActionDecision> {
        let control = control.unwrap_or_else(|| ActionControl::new(self.limits.timeout));
        let control = control.bounded(self.limits.timeout);
        let preparation = self.prepare(req, ctx, &control, approval);
        match self.machine.until_ready(&control, preparation).await? {
            Prepared::Return(outcome) => Ok(outcome),
            Prepared::Commit(commit) => {
                control.check()?;
                self.commits.fetch_add(1, Ordering::Relaxed);
                // Once submitted, storage owns the cancellation/commit
                // linearization point; always return its durable decision.
                let receipt =
                    self.storage
                        .commit_action(*commit)
                        .await
                        .map_err(|error| match error {
                            Error::ConstraintViolations { .. } => SandboxFault::Constraint.into(),
                            other => other,
                        })?;
                Ok(ActionDecision::Committed(receipt))
            }
        }
    }
    async fn precondition_taint(
        &self,
        req: &ActionInvocation,
        ctx: &AuthContext,
        manifest: &SemanticSnapshot,
        compiled: &ontobase_metamodel::CompiledOntology,
        action: &ontobase_metamodel::ActionContract,
    ) -> Result<TrustTier> {
        let focus = NodeId::from_be_bytes(
            req.input()
                .first_chunk()
                .copied()
                .ok_or(SandboxFault::Input)?,
        )
        .map_err(|_| SandboxFault::Input)?;
        let graph = Arc::new(
            SnapshotGraph::open_manifest(
                self.storage.as_ref(),
                manifest,
                ctx.snapshot.clone(),
                self.limits.graph,
            )
            .await?,
        );
        let grants = graph.authorize(ctx.clone(), self.security.clone()).await?;
        let evidence = PinnedEvidence { graph, grants };
        let precondition_trust = check_action_preconditions(
            compiled,
            self.storage.as_ref(),
            ctx,
            &evidence,
            action,
            focus,
            self.limits.validation,
        )
        .await
        .map_err(|e| match e {
            ValidationError::Storage(error) => error,
            ValidationError::BudgetExceeded => SandboxFault::Work.into(),
            other => Error::Backend {
                operation: "action preconditions",
                source: Box::new(other),
            },
        })?;
        Ok(req.taint().combine(precondition_trust))
    }
    async fn prepare(
        &self,
        req: ActionInvocation,
        ctx: &AuthContext,
        control: &ActionControl,
        approval: Option<&approval::Pending>,
    ) -> Result<Prepared> {
        control.check()?;
        let time = ctx.snapshot.valid_at.ok_or_else(|| Error::InvalidInput {
            field: "action valid_at",
            reason: "requires one business instant".into(),
        })?;
        if req.input().len() > self.limits.input_bytes {
            return Err(SandboxFault::Input.into());
        }
        if req.idempotency_key().is_empty() || req.idempotency_key().len() > 1024 {
            return Err(Error::InvalidInput {
                field: "idempotency key",
                reason: "must contain 1..=1024 UTF-8 bytes".into(),
            });
        }
        let manifest = self
            .catalog
            .read_manifest(&ctx.snapshot.branch, Some(ctx.snapshot.commit))
            .await?;
        if manifest.branch != ctx.snapshot.branch || manifest.commit != ctx.snapshot.commit {
            return Err(Error::PermissionDenied);
        }
        let bytes = self
            .catalog
            .read_ontology(manifest.branch.tenant, manifest.schema)
            .await?
            .ok_or(SandboxFault::Module)?;
        let model = OntologyDefinition::from_bytes(&bytes).map_err(model_error)?;
        if model.epoch != manifest.schema.0 {
            return Err(Error::PermissionDenied);
        }
        let compiled = model
            .compile(HierarchyBudget::default())
            .map_err(model_error)?;
        let action = compiled
            .definition()
            .actions
            .iter()
            .find(|a| a.name == req.action().name.as_ref())
            .ok_or(Error::PermissionDenied)?;
        let spec = ActionSpec {
            name: req.action().name.clone(),
            risk: (&action.risk).into(),
        };
        self.security
            .authorize_action_effects(ctx, &spec, &[], &[])
            .await?;
        if self.approval(&spec, req.taint())? && approval.is_none() {
            return Ok(Prepared::Return(ActionDecision::ApprovalRequired));
        }
        let digest = action.module_digest.ok_or(SandboxFault::Module)?;
        let key = ActionReceiptKey {
            branch: manifest.branch.clone(),
            principal: ctx.principal.clone(),
            namespace: ctx.namespace.clone(),
            action: spec.name.clone(),
            key: req.idempotency_key().into(),
        };
        let request_hash = request_hash(&req, ctx, time, manifest.schema, digest);
        if let Some(pending) = approval
            && (pending.hash != request_hash
                || pending.request.action().name != spec.name
                || pending.request.action().risk != spec.risk)
        {
            return Err(Error::PermissionDenied);
        }
        control.check()?;
        if let Some(receipt) = self
            .storage
            .lookup_action_receipt(&key, request_hash)
            .await?
        {
            if approval.is_some() {
                self.security.authorize_receipt_read(ctx, &key).await?;
            }
            return Ok(Prepared::Return(ActionDecision::Committed(receipt)));
        }
        if let Some(pending) = approval
            && manifest.commit != pending.ticket.snapshot.commit
        {
            return Err(Error::Conflict {
                expected: pending.ticket.snapshot.commit,
                actual: manifest.commit,
            });
        }
        let taint = self
            .precondition_taint(&req, ctx, &manifest, &compiled, action)
            .await?;
        if approval.is_some_and(|p| p.effective_taint < taint) {
            return Err(Error::PermissionDenied);
        }
        if self.approval(&spec, taint)? && approval.is_none() {
            return Ok(Prepared::Return(ActionDecision::ApprovalRequired));
        }
        let bytes = self.machine.execute(digest, req.input(), control)?;
        let (output, effects) = abi::decode_candidate(bytes, self.limits.max_effects)?;
        let writes = effects::authorize(
            self.storage.as_ref(),
            self.security.as_ref(),
            ctx,
            &spec,
            effects,
            taint,
            self.limits.max_history_rows,
        )
        .await?;
        control.check()?;
        Ok(Prepared::Commit(Box::new(ActionCommit {
            key,
            request_hash,
            expected_head: manifest.commit,
            writes,
            output,
            control: control.clone(),
        })))
    }
}

fn model_error(error: ontobase_metamodel::ModelError) -> Error {
    Error::Backend {
        operation: "pinned action schema",
        source: Box::new(error),
    }
}

// The branch, namespace, principal, action name and key are already part of
// the storage key. Exclude the expected head so a retry after a successful
// commit can recover its receipt. Bind every authority- or meaning-bearing
// parameter, including tag boundaries and the executable's schema and digest.
fn request_hash(
    req: &ActionInvocation,
    ctx: &AuthContext,
    time: TimestampNs,
    schema: SchemaEpoch,
    digest: [u8; 32],
) -> [u8; 32] {
    let mut hash = blake3::Hasher::new_derive_key("OntoBase action request v1");
    hash.update(&schema.0.to_be_bytes())
        .update(&digest)
        .update(&time.0.to_be_bytes())
        .update(&[match req.taint() {
            TrustTier::SystemVerified => 0,
            TrustTier::UserDirect => 1,
            TrustTier::ExternalUntrusted => 2,
        }])
        .update(&(req.input().len() as u64).to_be_bytes())
        .update(req.input());
    for tag in &ctx.policy_tags {
        hash.update(&(tag.len() as u64).to_be_bytes())
            .update(tag.as_bytes());
    }
    // Preserve the v0.1 receipt hash for ordinary invocations.
    if req.evidence_digest() != &[0; 32] {
        hash.update(b"\xffapproval-evidence-v1")
            .update(req.evidence_digest());
    }
    *hash.finalize().as_bytes()
}

#[async_trait]
impl ActionRuntime for KBox {
    async fn request_approval(
        &self,
        req: ActionInvocation,
        ctx: &AuthContext,
        control: ActionControl,
    ) -> Result<ActionOutcome> {
        self.issue_ticket(req, ctx, control).await
    }
    async fn resume_approved(
        &self,
        decision: &TrustedApproval,
        ctx: &AuthContext,
        control: ActionControl,
    ) -> Result<ActionOutcome> {
        self.resume_receipted(decision, ctx, control)
            .await
            .map(Into::into)
    }
    async fn invoke_controlled(
        &self,
        req: ActionInvocation,
        ctx: &AuthContext,
        control: ActionControl,
    ) -> Result<ActionOutcome> {
        KBox::invoke_controlled(self, req, ctx, control).await
    }
    async fn invoke(&self, req: ActionInvocation, ctx: &AuthContext) -> Result<ActionOutcome> {
        self.invoke_controlled(req, ctx, ActionControl::new(self.limits.timeout))
            .await
    }
}
