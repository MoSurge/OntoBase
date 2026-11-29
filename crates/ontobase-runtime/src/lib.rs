//! Composition root for an OntoBase instance. Applications supply all six plugins.
#![forbid(unsafe_code)]

use std::sync::Arc;

use ontobase_traits::{
    ActionGateDecision, ActionInvocation, ActionOutcome, ActionRuntime, AuthContext,
    CatalogControlPlane, Error, FederationProvider, ReasoningScheduler, Result, SecurityEvaluator,
    StorageBackend,
};

/// Named, required inputs let the compiler check that every plugin was supplied.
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
        OntoBase { plugins: self }
    }
}

pub struct OntoBase {
    plugins: OntoBaseBuilder,
}

impl OntoBase {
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

    pub fn federation(&self) -> &dyn FederationProvider {
        self.plugins.federation.as_ref()
    }

    /// Evaluate the plugin policy and the mandatory taint floor before dispatch.
    pub async fn invoke(&self, req: ActionInvocation, ctx: &AuthContext) -> Result<ActionOutcome> {
        let decision = self
            .plugins
            .security
            .evaluate_action_escalation(req.action(), req.taint());
        match decision.enforce(req.action().risk, req.taint()) {
            ActionGateDecision::Allow => self.plugins.action_runtime.invoke(req, ctx).await,
            ActionGateDecision::HitlApprovalRequired => Ok(ActionOutcome::ApprovalRequired),
            // Deny also covers decisions introduced by newer policy plugins.
            _ => Err(Error::PermissionDenied),
        }
    }
}
