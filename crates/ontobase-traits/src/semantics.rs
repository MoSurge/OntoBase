//! Point-in-time contracts for paraconsistent and hypothetical query views.
use crate::{EncodedValue, FactChange, FactId, NodeId, PredId, ReasoningTriple, ValidInterval};
use std::{collections::BTreeSet, time::Duration};

#[derive(Debug, Clone, Copy)]
pub struct ReasoningBudget {
    pub max_derived: usize,
    pub max_candidates: usize,
    pub max_depth: usize,
    pub max_bytes: usize,
    pub timeout: Duration,
}

impl Default for ReasoningBudget {
    fn default() -> Self {
        Self {
            max_derived: 5_000_000,
            max_candidates: 20_000_000,
            max_depth: 128,
            max_bytes: 512 << 20,
            timeout: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct L1Query {
    pub subject: Option<NodeId>,
    pub predicate: PredId,
    pub object: Option<EncodedValue>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ReasoningSpan {
    pub start: i64,
    pub end: Option<i64>,
}

impl From<ValidInterval> for ReasoningSpan {
    fn from(value: ValidInterval) -> Self {
        Self {
            start: value.start().0,
            end: value.end().map(|t| t.0),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub enum ConflictPolicy {
    #[default]
    QuarantineBoth,
    PreferHigherConfidence,
    PreferLatestValid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum ConflictKind {
    DisjointClasses,
    FunctionalProperty,
}

/// Both sides contain only evidence visible at the caller's snapshot.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct ConflictRecord {
    pub kind: ConflictKind,
    pub left: ReasoningTriple,
    pub right: ReasoningTriple,
    pub valid: ReasoningSpan,
    pub policy: ConflictPolicy,
    pub quarantined: [bool; 2],
    pub left_evidence: Vec<FactId>,
    pub right_evidence: Vec<FactId>,
}

/// Changes exist only for the lifetime of one simulation.
#[derive(Clone, Debug, Default)]
pub struct OverlayDelta {
    pub changes: Vec<FactChange>,
}

#[derive(Clone, Debug)]
pub struct SandboxRequest {
    pub goal: L1Query,
    pub delta: OverlayDelta,
    pub budget: ReasoningBudget,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SandboxOutcome {
    pub added: BTreeSet<ReasoningTriple>,
    pub removed: BTreeSet<ReasoningTriple>,
    pub conflicts_added: Vec<ConflictRecord>,
    pub conflicts_removed: Vec<ConflictRecord>,
}

/// Evidence influencing a request-local preview, including SHACL and both worlds.
#[derive(Debug, Clone)]
pub struct SandboxEvidence {
    pub outcome: SandboxOutcome,
    pub trust: crate::TrustTier,
    pub leaves: std::collections::BTreeMap<FactId, crate::TrustTier>,
}
