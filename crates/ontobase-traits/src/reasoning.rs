use std::{sync::Arc, time::Duration};

use crate::{Bytes, CommitEpoch, FactChange, FactId, Result, SchemaEpoch, async_trait};

/// One committed source transaction, including metadata-only transactions.
/// An insert can replace the prior value at the same SPO and valid start.
#[derive(Debug, Clone)]
pub struct StatedCommit {
    pub epoch: CommitEpoch,
    pub schema: SchemaEpoch,
    pub changes: Vec<FactChange>,
}

/// Durable, versioned engine recovery state for the complete closure at a source commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntailedCheckpoint {
    pub epoch: CommitEpoch,
    pub schema: SchemaEpoch,
    pub rules: [u8; 32],
    pub recovery: Bytes,
}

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
    /// Read the authorized _sys_conflicts relation at one business instant.
    async fn conflicts(
        &self,
        _ctx: &crate::AuthContext,
        _security: &dyn crate::SecurityEvaluator,
    ) -> Result<Vec<crate::ConflictRecord>> {
        Err(crate::Error::Unsupported {
            operation: "conflicts",
        })
    }
    /// Resolve an alias through authorized equality edges.
    async fn alias_facts(
        &self,
        _ctx: &crate::AuthContext,
        _subject: crate::NodeId,
        _security: &dyn crate::SecurityEvaluator,
    ) -> Result<Vec<crate::AliasFact>> {
        Err(crate::Error::Unsupported {
            operation: "alias_facts",
        })
    }
    /// Evaluate an isolated overlay at the requested source snapshot.
    async fn what_if(
        &self,
        _ctx: &crate::AuthContext,
        _request: crate::SandboxRequest,
        _security: &dyn crate::SecurityEvaluator,
    ) -> Result<crate::SandboxOutcome> {
        Err(crate::Error::Unsupported {
            operation: "what_if",
        })
    }
    /// Query boundary. The implementation checks complete proofs against the
    /// injected evaluator at the pinned snapshot before exposing scores or evidence.
    async fn explain_reasoning(
        &self,
        _ctx: &crate::AuthContext,
        _goal: crate::ReasoningTriple,
        _options: crate::ExplainOptions,
        _security: &dyn crate::SecurityEvaluator,
    ) -> Result<Option<crate::SnapshotExplanation>> {
        Err(crate::Error::Unsupported {
            operation: "authorized EXPLAIN REASONING",
        })
    }
    /// Notify a branch-bound scheduler after durable source commit. The journal
    /// supplies the exact delta, including updates made by other writers.
    async fn submit_committed(
        &self,
        _branch: &crate::BranchName,
        _epoch: CommitEpoch,
    ) -> Result<()> {
        Err(crate::Error::Unsupported {
            operation: "branch-scoped entailment",
        })
    }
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
