//! Public, authorized EXPLAIN REASONING result at a single transaction and business instant.
use crate::{
    Confidence, EncodedValue, FactId, FactRecord, NodeId, PredId, SnapshotView, TrustTier,
    ValidInterval,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ReasoningTriple {
    pub subject: NodeId,
    pub predicate: PredId,
    pub object: EncodedValue,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ScoreOrder {
    #[default]
    Viterbi,
    Godel,
    Tropical,
}

/// Deterministic rule coefficient. WMC random variables are Stated facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuleWeight {
    pub confidence: Confidence,
    pub cost: u64,
}
impl Default for RuleWeight {
    fn default() -> Self {
        Self {
            confidence: Confidence::ONE,
            cost: 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ExplainOptions {
    pub top_k: usize,
    pub order: ScoreOrder,
    pub exact_probability: bool,
    /// Optional Viterbi floor applied to authorized read results only.
    pub min_confidence: Option<Confidence>,
}
impl Default for ExplainOptions {
    fn default() -> Self {
        Self {
            top_k: 8,
            order: ScoreOrder::Viterbi,
            exact_probability: false,
            min_confidence: None,
        }
    }
}

/// Exact value = unsigned little-endian base-2^64 numerator / 2^fractional_bits.
/// Zero has a single zero limb and zero fractional bits.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct ExactDyadic {
    pub numerator_le: Vec<u64>,
    pub fractional_bits: usize,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct ExactScores {
    pub viterbi: ExactDyadic,
    pub godel: ExactDyadic,
    pub tropical: ExactDyadic,
}

#[derive(Debug, Clone, Eq, PartialEq, Ord, PartialOrd)]
pub enum PolicyAtom {
    Namespace(Arc<str>),
    Tag { namespace: Arc<str>, tag: Arc<str> },
}
pub type PolicyMonomial = BTreeSet<PolicyAtom>;

#[derive(Debug, Clone)]
pub enum Evidence {
    Stated(Arc<FactRecord>),
    Inferred(Arc<ProofNode>),
}
#[derive(Debug, Clone)]
pub struct ProofNode {
    pub conclusion: ReasoningTriple,
    pub rule: Arc<str>,
    pub weight: RuleWeight,
    pub premises: Vec<Evidence>,
    pub valid: ValidInterval,
}
#[derive(Debug, Clone)]
pub struct RankedProof<S = ExactScores> {
    pub tree: Arc<ProofNode>,
    pub leaves: Vec<FactId>,
    pub scores: S,
    pub trust: TrustTier,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum ProbabilityScope {
    AllAuthorized,
    SelectedProofs,
}
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct WeightedProbability<N = ExactDyadic> {
    pub value: N,
    pub scope: ProbabilityScope,
}

#[derive(Debug, Clone)]
pub struct Explanation<S = ExactScores, N = ExactDyadic> {
    pub scores: S,
    /// Authorized proof multiplicities per score tuple, before ranking and truncation.
    pub score_counts: Vec<(S, u64)>,
    pub proofs: Vec<RankedProof<S>>,
    /// Minimal policy terms after complete leaf authorization.
    pub monomials: Vec<PolicyMonomial>,
    /// Before absorption and Top-k; includes only caller-visible eligible proofs.
    pub monomial_counts: BTreeMap<PolicyMonomial, u64>,
    /// Every authorized elementary proof is represented in the returned list.
    pub complete: bool,
    pub probability: Option<WeightedProbability<N>>,
}

#[derive(Debug, Clone)]
pub struct SnapshotExplanation<S = ExactScores, N = ExactDyadic> {
    pub snapshot: SnapshotView,
    pub result: Explanation<S, N>,
}
