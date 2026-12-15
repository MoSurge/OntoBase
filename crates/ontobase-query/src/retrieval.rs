//! Snapshot-scoped entity and passage retrieval over governed graph evidence.
//! The graph has no public constructor: its population precedes every degree,
//! ranking, proof, and token-cost calculation.
mod pcst;
mod ppr;
#[cfg(test)]
mod tests;

use crate::join::JoinReservation;
use datafusion_execution::memory_pool::{MemoryConsumer, MemoryPool, MemoryReservation};
use ontobase_traits::*;
pub use pcst::{
    ContextTree, DirectedPredicate, EvidenceGoal, EvidenceTree, PcstStatus, RetrievalPlanV2,
    TOKENIZER, count_tokens,
};
pub use ppr::{PprOptions, PprRanking};
use std::{collections::BTreeMap, sync::Arc, time::Instant};

#[derive(Debug, Clone)]
pub struct RetrievalRequest {
    /// Non-negative restart weights from entity linking or passage retrieval.
    pub seeds: Vec<(NodeId, f64)>,
    /// Pinned two-directional Stated CSR + L0 relationships to traverse.
    pub edge_predicates: Vec<PredId>,
    /// Optional virtual or inferred relationships, with a grounded witness.
    pub ontology_predicates: Vec<PredId>,
    /// UTF-8 literals containing passage text. Resolve only governed facts.
    pub passage_predicates: Vec<PredId>,
    /// Outgoing assertions such as rdf:type that certify a seed's existence
    /// even when it has no traversable edge. They do not become transitions.
    pub seed_evidence_predicates: Vec<PredId>,
    pub max_nodes: usize,
    pub max_edges: usize,
}
impl Default for RetrievalRequest {
    fn default() -> Self {
        Self {
            seeds: Vec::new(),
            edge_predicates: Vec::new(),
            ontology_predicates: Vec::new(),
            passage_predicates: Vec::new(),
            seed_evidence_predicates: Vec::new(),
            max_nodes: 4096,
            max_edges: 16384,
        }
    }
}

pub(super) fn invalid(field: &'static str, reason: &'static str) -> Error {
    Error::InvalidInput {
        field,
        reason: reason.into(),
    }
}
pub(super) fn limit(
    epoch: CommitEpoch,
    resource: &'static str,
    used: usize,
    max: usize,
) -> Result<()> {
    if used <= max {
        return Ok(());
    }
    Err(Error::ReasoningBudget {
        epoch,
        stratum: None,
        rule: None,
        resource,
        used: max.saturating_add(1),
        limit: max,
    })
}
fn number(node: NodeId) -> u64 {
    u64::from_be_bytes(node.to_be_bytes())
}

pub(crate) struct Node {
    pub(crate) id: NodeId,
    /// Complete NDJSON node record, including its authorized passage records.
    pub(crate) line: String,
}
pub(crate) struct Edge {
    pub(crate) ends: [usize; 2],
    pub(crate) predicate: PredId,
    pub(crate) line: String,
}

pub struct RetrievalGraph {
    pub(crate) ctx: AuthContext,
    pub(crate) nodes: Vec<Node>,
    pub(crate) edges: Vec<Edge>,
    pub(crate) adjacency: Vec<Vec<(usize, usize)>>,
    pub(crate) seeds: BTreeMap<NodeId, f64>,
    pub(crate) trust: TrustTier,
    pub(crate) budget: ReasoningBudget,
    pub(crate) identity: Arc<()>,
    pub(crate) pool: Arc<dyn MemoryPool>,
    pub(crate) _resident: JoinReservation,
}
impl RetrievalGraph {
    pub fn context(&self) -> &AuthContext {
        &self.ctx
    }
    pub fn trust(&self) -> TrustTier {
        self.trust
    }
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }
    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }
    /// Deterministic, caller-visible relation and proof records.
    pub fn explanations(&self) -> impl Iterator<Item = &str> {
        self.edges.iter().map(|e| e.line.as_str())
    }
    /// Bind the complete authorized graph disclosed to an in-process decision,
    /// including Passage-only seeds with no traversable edge.
    pub fn evidence_digest(&self) -> [u8; 32] {
        let mut hash = blake3::Hasher::new_derive_key("OntoBase authorized retrieval evidence v1");
        for count in [self.seeds.len(), self.nodes.len(), self.edges.len()] {
            hash.update(&(count as u64).to_be_bytes());
        }
        for (node, weight) in &self.seeds {
            hash.update(&node.to_be_bytes())
                .update(&weight.to_bits().to_be_bytes());
        }
        for record in self
            .nodes
            .iter()
            .map(|n| &n.line)
            .chain(self.edges.iter().map(|e| &e.line))
        {
            hash.update(&(record.len() as u64).to_be_bytes())
                .update(record.as_bytes());
        }
        *hash.finalize().as_bytes()
    }
    fn meter(&self, workspace: usize) -> Result<Meter> {
        limit(
            self.ctx.snapshot.commit,
            "retrieval workspace",
            workspace,
            self.budget.max_bytes,
        )?;
        let memory = MemoryConsumer::new("PPR/PCST").register(&self.pool);
        memory.try_grow(workspace).map_err(pool_error)?;
        Ok(Meter {
            memory,
            start: Instant::now(),
            epoch: self.ctx.snapshot.commit,
            budget: self.budget,
            visits: 0,
        })
    }
}
struct Meter {
    memory: MemoryReservation,
    start: Instant,
    epoch: CommitEpoch,
    budget: ReasoningBudget,
    visits: usize,
}
fn pool_error(source: datafusion_common::DataFusionError) -> Error {
    Error::Backend {
        operation: "retrieval memory pool",
        source: Box::new(source),
    }
}
impl Meter {
    fn visit(&mut self, n: usize) -> Result<()> {
        self.visits = self.visits.saturating_add(n);
        limit(
            self.epoch,
            "retrieval work",
            self.visits,
            self.budget.max_candidates,
        )?;
        if self.start.elapsed() >= self.budget.timeout {
            return Err(Error::Timeout {
                operation: "graph retrieval",
                timeout: self.budget.timeout,
            });
        }
        Ok(())
    }
}
