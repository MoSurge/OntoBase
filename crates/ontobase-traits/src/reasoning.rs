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
/// Canonical source part of the v1 replay transcript. Storage verifiers and
/// reasoning materializers feed these exact byte slices into BLAKE3 in order.
impl StatedCommit {
    pub fn visit_recovery_v1(&self, previous: &[u8; 32], mut write: impl FnMut(&[u8])) {
        write(previous);
        write(&self.epoch.0.to_be_bytes());
        write(&self.schema.0.to_be_bytes());
        for c in &self.changes {
            visit_change(c, &mut write);
        }
    }
}

pub(crate) fn visit_change(c: &FactChange, write: &mut impl FnMut(&[u8])) {
    use crate::{ChangeKind, FactKind, TrustTier};
    let f = &c.fact;
    let op = match c.kind {
        ChangeKind::Insert => 0,
        ChangeKind::Retract => 1,
    };
    let kind = match f.handle.kind {
        FactKind::Stated => 0,
        FactKind::Inferred => 1,
    };
    let trust = match f.handle.trust {
        TrustTier::SystemVerified => 0,
        TrustTier::UserDirect => 1,
        TrustTier::ExternalUntrusted => 2,
    };
    write(&[op, kind, trust]);
    write(&f.handle.tenant.0.to_be_bytes());
    write(&f.handle.id.to_be_bytes());
    write(&f.subject.to_be_bytes());
    write(&f.predicate.to_be_bytes());
    framed(write, f.object.as_bytes());
    write(&f.valid.start().0.to_be_bytes());
    write(&[u8::from(f.valid.end().is_some())]);
    if let Some(t) = f.valid.end() {
        write(&t.0.to_be_bytes());
    }
    framed(write, f.handle.namespace.as_bytes());
    write(&(f.handle.policy_tags.len() as u64).to_be_bytes());
    for tag in &*f.handle.policy_tags {
        framed(write, tag.as_bytes());
    }
    write(&f.confidence.to_bits().to_be_bytes());
    write(&[u8::from(f.props_ref.is_some())]);
    if let Some(p) = f.props_ref {
        write(&p.0.to_be_bytes());
    }
}
fn framed(write: &mut impl FnMut(&[u8]), data: &[u8]) {
    write(&(data.len() as u64).to_be_bytes());
    write(data);
}
/// Canonical allocation part of the same transcript. An allocation remains
/// committed after its last visible interval has been withdrawn.
pub fn visit_inferred_allocation_v1(
    previous: &[u8; 32],
    subject: crate::NodeId,
    predicate: crate::PredId,
    object: crate::EncodedValue,
    id: FactId,
    mut write: impl FnMut(&[u8]),
) {
    write(b"OntoBase inferred identity v1");
    write(previous);
    write(&subject.to_be_bytes());
    write(&predicate.to_be_bytes());
    framed(&mut write, object.as_bytes());
    write(&id.to_be_bytes());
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

/// Read-only entailment over a pinned source epoch. Inline replay is bounded
/// by both source commits and changes, and never publishes its draft.
#[derive(Debug, Clone, Copy, Default)]
pub enum EntailmentRead {
    #[default]
    EventualSnapshot,
    ReadMyWrites,
    StrictInlineDelta {
        max_commits: usize,
        max_changes: usize,
    },
}

/// Per-request authorization, including both endpoints' segment ordinal grants.
#[async_trait]
pub trait QueryEvidence: Send + Sync {
    /// Pinned liveness and ordinal grants for a logical proof head, including
    /// rule constants that did not occur in a Stated leaf.
    fn visible_endpoints(&self, _triple: crate::ReasoningTriple) -> Result<bool> {
        Err(crate::Error::Unsupported {
            operation: "pinned proof endpoint grants",
        })
    }
    async fn historical_grants(
        &self,
        _ctx: &crate::AuthContext,
        _rows: &[crate::FactRecord],
    ) -> Result<crate::HistoryGrants> {
        Err(crate::Error::Unsupported {
            operation: "historical query evidence",
        })
    }
    async fn allowed(
        &self,
        ctx: &crate::AuthContext,
        rows: &[crate::FactRecord],
    ) -> Result<crate::RoaringBitmap>;
}

pub struct ReasonedRows {
    pub facts: Vec<crate::FactRecord>,
    pub visits: usize,
}

/// An owned charge, and a fresh reader factory over the immutable authorized
/// state. The host may only request this on snapshots with identical budgets.
pub type AuthorizedPinV1 = (
    usize,
    Arc<dyn Fn(crate::ReasoningBudget) -> Arc<dyn QueryEntailment> + Send + Sync>,
);

/// An immutable read session obtained from the injected scheduler. Row handles
/// retain the physical witness across virtual L1 rewrites.
#[async_trait]
pub trait QueryEntailment: Send + Sync {
    /// Optional cache admission evidence for a domain-local immutable pin.
    /// Include the proof bag, support indexes and lexical backing storage.
    /// Unknown or mutable views cannot be retained beyond a request.
    fn authorized_pin_v1(&self) -> Option<AuthorizedPinV1> {
        None
    }

    /// Available only on the view returned by `pin_authorized_roots`.
    async fn rdf_projection(
        &self,
        _ctx: &crate::AuthContext,
        _predicates: &std::collections::BTreeSet<crate::PredId>,
        _endpoints: &dyn crate::RdfEndpointGrants,
        _budget: crate::ReasoningBudget,
    ) -> Result<(crate::RdfQueryRows, crate::ReasoningBudget)> {
        Err(crate::Error::Unsupported {
            operation: "authorized RDF projection",
        })
    }
    async fn alias_facts(
        &self,
        _ctx: &crate::AuthContext,
        _subject: crate::NodeId,
        _evidence: &dyn QueryEvidence,
        _budget: crate::ReasoningBudget,
    ) -> Result<Vec<crate::AliasFact>> {
        Err(crate::Error::Unsupported {
            operation: "pinned alias facts",
        })
    }
    async fn explain(
        &self,
        _ctx: &crate::AuthContext,
        _goal: crate::ReasoningTriple,
        _options: crate::ExplainOptions,
        _evidence: &dyn QueryEvidence,
        _budget: crate::ReasoningBudget,
    ) -> Result<Option<crate::SnapshotExplanation>> {
        Err(crate::Error::Unsupported {
            operation: "pinned graph explanation",
        })
    }
    /// One grounded proof at the pinned instant, after checking each source
    /// slot (including its endpoint grants). The visit count is executor-only.
    async fn retrieval_proof(
        &self,
        _ctx: &crate::AuthContext,
        _id: FactId,
        _evidence: &dyn QueryEvidence,
        _budget: crate::ReasoningBudget,
    ) -> Result<(Option<Arc<crate::ProofNode>>, usize)> {
        Err(crate::Error::Unsupported {
            operation: "pinned retrieval proof",
        })
    }
    /// Return only authorized rows. Physical predicate names and visit counts stay in the executor.
    async fn closure_rows(
        &self,
        _ctx: &crate::AuthContext,
        _declared: &std::collections::BTreeSet<crate::PredId>,
        _all: bool,
        _evidence: &dyn QueryEvidence,
        _budget: crate::ReasoningBudget,
    ) -> Result<Vec<crate::FactRecord>> {
        Err(crate::Error::Unsupported {
            operation: "authorized closure comparison",
        })
    }
    fn branch(&self) -> &crate::BranchName;
    fn schema(&self) -> SchemaEpoch;
    fn epoch(&self) -> CommitEpoch;
    fn rules(&self) -> [u8; 32];
    /// True only if the pinned catalog completely describes the program, weights and governance.
    fn catalog_program(&self) -> bool {
        false
    }
    fn govern(
        &self,
        row: &crate::FactRecord,
        at: Option<crate::TimestampNs>,
        budget: crate::ReasoningBudget,
    ) -> Result<(Vec<crate::ValidInterval>, usize)>;
    async fn scan(
        &self,
        ctx: &crate::AuthContext,
        query: crate::L1Query,
        evidence: &dyn QueryEvidence,
        budget: crate::ReasoningBudget,
    ) -> Result<ReasonedRows>;
}

#[async_trait]
pub trait ReasoningScheduler: Send + Sync {
    /// Pin global governance while projecting only the supplied authorized roots.
    /// Proposed changes, if any, are evaluated in private request state.
    async fn pin_global_rdf(
        &self,
        _manifest: &crate::SemanticSnapshot,
        _ctx: &crate::AuthContext,
        _roots: crate::RdfStatedCommit,
        _proposed: &[crate::RdfMemberChange],
        _budget: crate::ReasoningBudget,
    ) -> Result<Arc<dyn QueryEntailment>> {
        Err(crate::Error::Unsupported {
            operation: "global RDF governance",
        })
    }
    /// Build a request-owned closure over a trusted host's fully authorized,
    /// time-clipped Stated roots. Scope and rule fingerprint are pinned to a
    /// published checkpoint. No persistent inferred identity is implied.
    async fn pin_authorized_roots(
        &self,
        _manifest: &crate::SemanticSnapshot,
        _ctx: &crate::AuthContext,
        _roots: crate::RdfStatedCommit,
        _budget: crate::ReasoningBudget,
    ) -> Result<Arc<dyn QueryEntailment>> {
        Err(crate::Error::Unsupported {
            operation: "pin authorized reasoning roots",
        })
    }
    async fn pin_query(
        &self,
        _manifest: &crate::SemanticSnapshot,
        _mode: EntailmentRead,
        _budget: crate::ReasoningBudget,
    ) -> Result<Arc<dyn QueryEntailment>> {
        Err(crate::Error::Unsupported {
            operation: "pin query entailment",
        })
    }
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
    /// Evaluate request-local dictionary values alongside grounded evidence.
    async fn what_if_with_texts(
        &self,
        ctx: &crate::AuthContext,
        request: crate::SandboxRequest,
        texts: &std::collections::BTreeMap<u64, String>,
        security: &dyn crate::SecurityEvaluator,
    ) -> Result<crate::SandboxEvidence> {
        if !texts.is_empty() {
            return Err(crate::Error::Unsupported {
                operation: "request-local dictionary",
            });
        }
        Ok(crate::SandboxEvidence {
            outcome: self.what_if(ctx, request, security).await?,
            trust: crate::TrustTier::ExternalUntrusted,
            leaves: Default::default(),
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
