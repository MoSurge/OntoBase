use std::{sync::Arc, time::Duration};

use crate::{CommitEpoch, FactChange, FactId, Result, async_trait};

#[derive(Debug, Clone, Default)]
pub struct FactDeltaBatch {
    pub changes: Vec<FactChange>,
}

/// All premises of one derivation. Multiple derivations may share a conclusion.
#[derive(Debug, Clone)]
pub struct Derivation {
    pub rule: Arc<str>,
    pub premises: Arc<[FactId]>,
    pub conclusion: FactId,
}

#[derive(Debug, Clone)]
pub struct DerivationProofDag {
    pub root: FactId,
    pub derivations: Vec<Derivation>,
    /// Filled by the query-side WMC path when requested.
    pub exact_probability: Option<f64>,
}

#[async_trait]
pub trait ReasoningScheduler: Send + Sync {
    async fn submit_delta(&self, epoch: CommitEpoch, delta: FactDeltaBatch) -> Result<()>;
    /// Return the highest fully entailed epoch, at least the requested epoch, or time out.
    async fn wait_entailed(
        &self,
        target_epoch: CommitEpoch,
        timeout: Duration,
    ) -> Result<CommitEpoch>;
    /// Return internal provenance. Callers exposing proofs must authorize every visible premise.
    async fn explain_fact(&self, fact_id: FactId, exact_wmc: bool) -> Result<DerivationProofDag>;
}
