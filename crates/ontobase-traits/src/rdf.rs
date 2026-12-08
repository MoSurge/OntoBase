//! Snapshot-scoped RDF assertion members. Only a trusted write host assigns IDs.
use std::collections::{BTreeMap, BTreeSet};

use crate::{ActionCommit, Bytes, FactChange, NodeId, StatedCommit, WriteLease};

/// Select the conflict population at a fixed transaction and valid time.
#[derive(Debug, Default, Copy, Clone, Eq, PartialEq)]
#[non_exhaustive]
pub enum GovernanceView {
    #[default]
    Global,
    AuthorizedDomain,
}

/// Logical rows can share their asserted witness over L1 rewrites. On L2
/// heads the exact score and all grounded proof alternatives are slice-local.
#[derive(Debug, Clone)]
pub struct RdfProofSlice {
    pub head: crate::FactId,
    pub triple: crate::ReasoningTriple,
    pub valid: crate::ValidInterval,
    /// Viterbi score of each ranked proof rounded to nearest-even binary16.
    pub confidence: std::sync::Arc<[crate::Confidence]>,
    pub explanation: std::sync::Arc<crate::Explanation>,
}

#[derive(Debug, Default)]
pub struct RdfQueryRows {
    pub stated: Vec<crate::FactRecord>,
    pub closure: Vec<crate::FactRecord>,
    /// L1/alias rows whose SPO differs from the physical Stated witness. The
    /// path contains the authorized equality edges for precisely this slice.
    pub rewrites: Vec<(crate::FactRecord, Vec<crate::FactHandle>)>,
    pub terms: BTreeMap<crate::FactId, Bytes>,
    pub proofs: Vec<RdfProofSlice>,
    pub aliases: Vec<(NodeId, crate::AliasFact)>,
}

/// Resolve L0 liveness and immutable ordinal grants for root and logical
/// endpoints in the same fixed snapshot. A fact grant alone is insufficient.
#[crate::async_trait]
pub trait RdfEndpointGrants: Sync + Send {
    /// `nodes` is sorted and duplicate-free. Return a subset of this input.
    async fn visible_nodes(&self, nodes: &[NodeId]) -> crate::Result<BTreeSet<NodeId>>;
}

#[derive(Debug, Clone)]
pub struct RdfMemberChange {
    pub change: FactChange,
    /// Versioned host encoding of the exact RDF terms and their portable provenance.
    /// Immutable for the lifetime of this member, including a shortened interval.
    pub terms: Bytes,
}

#[derive(Debug, Clone)]
pub struct RdfCommit {
    pub action: ActionCommit,
    pub lease: WriteLease,
    pub texts: BTreeMap<u64, String>,
    /// Newly allocated resources must not already identify a historical native or RDF node.
    pub fresh_nodes: BTreeSet<NodeId>,
    pub members: Vec<RdfMemberChange>,
}

#[derive(Debug, Clone)]
pub struct RdfStatedCommit {
    pub native: StatedCommit,
    pub members: Vec<RdfMemberChange>,
}

impl RdfStatedCommit {
    /// Preserve the v0.2 transcript on native-only commits. Bind every independent
    /// member's complete change, identity, exact lexical form and datatype on RDF commits.
    pub fn visit_recovery(&self, previous: &[u8; 32], mut write: impl FnMut(&[u8])) {
        self.native.visit_recovery_v1(previous, &mut write);
        if !self.members.is_empty() {
            write(b"OntoBase/RDF/members/1");
            write(&(self.members.len() as u64).to_be_bytes());
            for member in &self.members {
                crate::reasoning::visit_change(&member.change, &mut write);
                write(&(member.terms.len() as u64).to_be_bytes());
                write(&member.terms);
            }
        }
    }
}
