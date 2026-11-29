use std::{collections::BTreeSet, sync::Arc};

use crate::{FactId, Result, RoaringBitmap, SegmentId, SnapshotView, TenantId, async_trait};

pub type PolicyTagSet = BTreeSet<Arc<str>>;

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
        }
    }

    pub fn action(&self) -> &ActionSpec {
        &self.action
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
}

#[async_trait]
pub trait SecurityEvaluator: Send + Sync {
    /// Select candidate indices at the auth snapshot. Inferred facts require a
    /// complete authorized derivation. Exclude candidates without such a proof.
    async fn filter_facts(
        &self,
        ctx: &AuthContext,
        candidates: &[FactHandle],
    ) -> Result<RoaringBitmap>;
    /// Return visible local ordinals for this immutable segment at the auth snapshot.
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
    /// Execute an action released by the engine's security gate.
    async fn invoke(&self, req: ActionInvocation, ctx: &AuthContext) -> Result<ActionOutcome>;
}

#[cfg(test)]
mod tests {
    use super::*;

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
