use std::{collections::BTreeSet, sync::Arc};

use crate::{FactId, Result, RoaringBitmap, SegmentId, SnapshotView, TenantId, async_trait};

pub type PolicyTagSet = BTreeSet<Arc<str>>;

/// One canonical union of authorized business intervals per input handle, in
/// candidate order. An empty row denies that candidate for the entire history.
#[derive(Debug)]
pub struct HistoryGrants(Vec<Vec<crate::ValidInterval>>);

impl HistoryGrants {
    pub fn new(rows: Vec<Vec<crate::ValidInterval>>) -> Self {
        Self(rows.into_iter().map(crate::ValidInterval::union).collect())
    }
    /// Explicit opt-in for a policy whose grants are independent of business time.
    pub fn time_invariant(mask: &RoaringBitmap, count: usize) -> Result<Self> {
        Self::from_mask(mask, count, crate::ValidInterval::ALL)
    }
    pub fn from_mask(
        mask: &RoaringBitmap,
        count: usize,
        valid: crate::ValidInterval,
    ) -> Result<Self> {
        if mask.max().is_some_and(|i| i as usize >= count) {
            return Err(crate::Error::PermissionDenied);
        }
        let mut rows = vec![Vec::new(); count];
        for i in mask {
            rows[i as usize].push(valid);
        }
        Ok(Self(rows))
    }
    pub fn into_rows(self, expected: usize) -> Result<Vec<Vec<crate::ValidInterval>>> {
        if self.0.len() != expected {
            return Err(crate::Error::PermissionDenied);
        }
        Ok(self.0)
    }
}

/// Authorize at the caller's instant, or require the plugin's explicit history
/// contract. No point decision can grant a second business instant.
pub async fn authorized_intervals(
    security: &dyn SecurityEvaluator,
    ctx: &AuthContext,
    handles: &[FactHandle],
) -> Result<Vec<Vec<crate::ValidInterval>>> {
    let grants = match ctx.snapshot.valid_at {
        None => security.historical_grants(ctx, handles).await?,
        Some(t) => HistoryGrants::from_mask(
            &security.filter_facts(ctx, handles).await?,
            handles.len(),
            crate::ValidInterval::at(t),
        )?,
    };
    grants.into_rows(handles.len())
}

/// Ordered by increasing taint. External passages and extracted facts must
/// carry `ExternalUntrusted` through retrieval, reasoning and action dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TrustTier {
    SystemVerified,
    UserDirect,
    ExternalUntrusted,
}

impl TrustTier {
    pub fn combine(self, other: Self) -> Self {
        self.max(other)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FactKind {
    Stated = 0x00,
    Inferred = 0x01,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactHandle {
    pub id: FactId,
    pub tenant: TenantId,
    pub namespace: Arc<str>,
    pub kind: FactKind,
    pub trust: TrustTier,
    pub policy_tags: Arc<PolicyTagSet>,
}

#[derive(Debug, Clone)]
pub struct AuthContext {
    pub snapshot: SnapshotView,
    pub principal: Arc<str>,
    pub namespace: Arc<str>,
    pub policy_tags: PolicyTagSet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionRisk {
    ReadOnly,
    AutoCommit,
    HitlApprovalRequired,
}

#[derive(Debug, Clone)]
pub struct ActionSpec {
    pub name: Arc<str>,
    pub risk: ActionRisk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ActionGateDecision {
    Allow,
    HitlApprovalRequired,
    Deny,
}

impl ActionGateDecision {
    /// Apply the mandatory risk/taint floor while retaining stricter plugin decisions.
    #[must_use]
    pub fn enforce(self, risk: ActionRisk, taint: TrustTier) -> Self {
        match (self, risk, taint) {
            (Self::Allow, ActionRisk::HitlApprovalRequired, _)
            | (Self::Allow, ActionRisk::AutoCommit, TrustTier::ExternalUntrusted) => {
                Self::HitlApprovalRequired
            }
            _ => self,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ActionInvocation {
    action: ActionSpec,
    idempotency_key: Arc<str>,
    input: Arc<[u8]>,
    taint: TrustTier,
    evidence_digest: [u8; 32],
    impact: crate::ApprovalImpact,
}

impl ActionInvocation {
    /// Include the origin of the request and every fact or passage used to choose it.
    pub fn new(
        action: ActionSpec,
        idempotency_key: Arc<str>,
        input: Arc<[u8]>,
        origin: TrustTier,
        context: impl IntoIterator<Item = TrustTier>,
    ) -> Self {
        Self {
            action,
            idempotency_key,
            input,
            taint: context.into_iter().fold(origin, TrustTier::combine),
            evidence_digest: [0; 32],
            impact: crate::ApprovalImpact::NotSimulated,
        }
    }

    pub fn action(&self) -> &ActionSpec {
        &self.action
    }

    pub fn with_evidence_digest(mut self, digest: [u8; 32]) -> Self {
        self.evidence_digest = digest;
        self
    }
    pub fn evidence_digest(&self) -> &[u8; 32] {
        &self.evidence_digest
    }
    /// A trusted adapter attaches the projection of an authorized sandbox run
    /// generated for these exact catalog-bound arguments.
    pub fn with_simulation(mut self, preview: &crate::SandboxEvidence) -> Self {
        let outcome = &preview.outcome;
        self.impact = crate::ApprovalImpact::Simulated {
            additions: outcome.added.len() as u64,
            withdrawals: outcome.removed.len() as u64,
            conflicts_added: outcome.conflicts_added.len() as u64,
            conflicts_removed: outcome.conflicts_removed.len() as u64,
        };
        self.taint = self.taint.combine(preview.trust);
        self
    }
    pub fn approval_impact(&self) -> &crate::ApprovalImpact {
        &self.impact
    }

    /// Caller-supplied key shared by all attempts at this logical action.
    pub fn idempotency_key(&self) -> &str {
        &self.idempotency_key
    }

    pub fn input(&self) -> &[u8] {
        &self.input
    }

    pub fn into_input(self) -> Arc<[u8]> {
        self.input
    }

    pub fn taint(&self) -> TrustTier {
        self.taint
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ActionOutcome {
    Completed(Arc<[u8]>),
    ApprovalRequired,
    ApprovalPending(crate::ApprovalTicket),
}

#[async_trait]
pub trait SecurityEvaluator: Send + Sync {
    /// Opt in to candidate enumeration restricted to this namespace and subsets
    /// of the caller's tags. Per-fact, temporal and lineage checks still apply.
    async fn authorize_rdf_scope(&self, _ctx: &AuthContext) -> Result<()> {
        Err(crate::Error::Unsupported {
            operation: "RDF authorization scope",
        })
    }
    async fn authorize_bundle(
        &self,
        _ctx: &AuthContext,
        _permission: crate::BundlePermission,
    ) -> Result<()> {
        Err(crate::Error::PermissionDenied)
    }
    /// A trusted fingerprint of the caller's effective grants at this exact
    /// (commit, business time). Rotate it when external grants change. Returning
    /// None disables reading and recording access heat under this evaluator.
    async fn memory_access_domain(&self, _ctx: &AuthContext) -> Result<Option<crate::Bytes>> {
        Ok(None)
    }
    /// Authorize replacement of all business-time values of this slot, including
    /// hidden values. A partial fact-level write grant cannot authorize this operation.
    async fn authorize_memory_slot(
        &self,
        _ctx: &AuthContext,
        _slot: crate::MemorySlot,
    ) -> Result<()> {
        Err(crate::Error::PermissionDenied)
    }
    /// Authorize tenant catalog administration or full schema-rule disclosure.
    /// Row-level grants alone do not entitle a caller to catalog metadata.
    async fn authorize_catalog(
        &self,
        _ctx: &AuthContext,
        _branch: &crate::BranchName,
        _permission: crate::CatalogPermission,
    ) -> Result<()> {
        Err(crate::Error::PermissionDenied)
    }
    /// A frozen catalog grant for publishing declarations even when no row is visible.
    async fn disclose_lake_core_schema(&self, _ctx: &AuthContext) -> Result<bool> {
        Ok(false)
    }
    /// Grant access to the complete object-local projection of this class.
    async fn authorize_grammar(&self, _ctx: &AuthContext, _class: crate::ConceptId) -> Result<()> {
        Err(crate::Error::PermissionDenied)
    }
    /// Revalidate both actors at the current head before using a trusted decision.
    async fn authorize_approval(
        &self,
        _approver: &AuthContext,
        _requester: &AuthContext,
        _action: &ActionSpec,
    ) -> Result<()> {
        Err(crate::Error::PermissionDenied)
    }

    /// A pending ticket is scoped to a caller; returning a durable receipt
    /// after the source head has advanced additionally requires current read rights.
    async fn authorize_receipt_read(
        &self,
        _ctx: &AuthContext,
        _key: &crate::ActionReceiptKey,
    ) -> Result<()> {
        Err(crate::Error::PermissionDenied)
    }
    /// Check invocation rights on the pinned action (both slices empty before
    /// execution). For candidates, authorize every full effective interval,
    /// including replacement/retraction of prior protected rows. Read access
    /// alone never authorizes a state change.
    async fn authorize_action_effects(
        &self,
        _ctx: &AuthContext,
        _action: &ActionSpec,
        _previous: &[crate::FactRecord],
        _proposed: &[crate::FactChange],
    ) -> Result<()> {
        Err(crate::Error::PermissionDenied)
    }

    /// A history request (valid_at=None) requires an explicit grant for each
    /// returned interval. Empty input also probes support without reading data.
    async fn historical_grants(
        &self,
        _ctx: &AuthContext,
        _candidates: &[FactHandle],
    ) -> Result<HistoryGrants> {
        Err(crate::Error::Unsupported {
            operation: "historical authorization intervals",
        })
    }
    /// Select candidate indices at the auth snapshot. Inferred facts require a
    /// complete authorized derivation. Exclude candidates without such a proof.
    async fn filter_facts(
        &self,
        ctx: &AuthContext,
        candidates: &[FactHandle],
    ) -> Result<RoaringBitmap>;
    /// Return visible local ordinals for this immutable segment at the auth snapshot.
    /// In a history view only include ordinals permitted throughout the view.
    /// More granular fact grants further restrict the returned business intervals.
    async fn allowed_ordinals(&self, ctx: &AuthContext, seg_id: SegmentId)
    -> Result<RoaringBitmap>;

    fn evaluate_action_escalation(
        &self,
        action: &ActionSpec,
        taint: TrustTier,
    ) -> ActionGateDecision {
        ActionGateDecision::Allow.enforce(action.risk, taint)
    }
}

#[async_trait]
pub trait ActionRuntime: Send + Sync {
    /// Negotiated only after the mandatory gate has stopped execution. This
    /// method records a pending decision and must never execute the guest.
    async fn request_approval(
        &self,
        _req: ActionInvocation,
        _ctx: &AuthContext,
        control: crate::ActionControl,
    ) -> Result<ActionOutcome> {
        control.check()?;
        Ok(ActionOutcome::ApprovalRequired)
    }
    async fn resume_approved(
        &self,
        _decision: &crate::TrustedApproval,
        _requester: &AuthContext,
        control: crate::ActionControl,
    ) -> Result<ActionOutcome> {
        control.check()?;
        Err(crate::Error::Unsupported {
            operation: "trusted approval recovery",
        })
    }
    /// Execute an action released by the engine's security gate.
    async fn invoke(&self, req: ActionInvocation, ctx: &AuthContext) -> Result<ActionOutcome>;

    /// Hosts exposing request cancellation must hand the same signal to their
    /// atomic commit implementation. Legacy plugins can opt into this contract.
    async fn invoke_controlled(
        &self,
        _req: ActionInvocation,
        _ctx: &AuthContext,
        control: crate::ActionControl,
    ) -> Result<ActionOutcome> {
        control.check()?;
        Err(crate::Error::Unsupported {
            operation: "cancellable action",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_unions_keep_extreme_instants_and_open_ends() {
        use crate::{TimestampNs as T, ValidInterval as V};
        let first = V::at(T(i64::MIN));
        let last = V::at(T(i64::MAX));
        let middle = V::new(T(i64::MIN + 1), Some(T(i64::MAX))).unwrap();
        assert_eq!(V::union(vec![last, first, middle, first]), [V::ALL]);
        assert_eq!(
            V::intersect_unions(&[first, last], &[V::ALL]),
            [first, last]
        );
        assert_eq!(first.intersection(middle), None);
        assert!(last.contains(T(i64::MAX)));
        assert!(HistoryGrants::new(vec![vec![last]]).into_rows(0).is_err());
    }

    #[test]
    fn untrusted_premise_survives_trusted_context_and_requires_approval() {
        let invocation = ActionInvocation::new(
            ActionSpec {
                name: "update".into(),
                risk: ActionRisk::AutoCommit,
            },
            "update-42".into(),
            Arc::from([]),
            TrustTier::UserDirect,
            [TrustTier::ExternalUntrusted, TrustTier::SystemVerified],
        );
        assert_eq!(invocation.taint, TrustTier::ExternalUntrusted);
        assert_eq!(
            ActionGateDecision::Allow.enforce(invocation.action.risk, invocation.taint),
            ActionGateDecision::HitlApprovalRequired,
        );
    }

    #[test]
    fn mandatory_floor_preserves_denial_and_prior_approval_requirements() {
        for risk in [
            ActionRisk::ReadOnly,
            ActionRisk::AutoCommit,
            ActionRisk::HitlApprovalRequired,
        ] {
            for tier in [
                TrustTier::SystemVerified,
                TrustTier::UserDirect,
                TrustTier::ExternalUntrusted,
            ] {
                assert_eq!(
                    ActionGateDecision::Deny.enforce(risk, tier),
                    ActionGateDecision::Deny
                );
                assert_eq!(
                    ActionGateDecision::HitlApprovalRequired.enforce(risk, tier),
                    ActionGateDecision::HitlApprovalRequired
                );
            }
        }
        assert_eq!(
            ActionGateDecision::Allow.enforce(ActionRisk::AutoCommit, TrustTier::UserDirect),
            ActionGateDecision::Allow
        );
        assert_eq!(
            ActionGateDecision::Allow
                .enforce(ActionRisk::HitlApprovalRequired, TrustTier::SystemVerified),
            ActionGateDecision::HitlApprovalRequired
        );
    }
}
