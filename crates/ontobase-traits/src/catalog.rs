use std::sync::Arc;

use crate::{ConceptId, DecimalScale, PredId, Result, SegmentId, TimestampNs, async_trait};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct CommitEpoch(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SchemaEpoch(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TenantId(pub u16);

/// A branch is always qualified by its tenant, including when creating a branch.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BranchName {
    pub tenant: TenantId,
    pub name: Arc<str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotView {
    pub branch: BranchName,
    pub commit: CommitEpoch,
    /// Some(t) selects the valid-time slice at t. None includes every valid
    /// interval visible at this branch and transaction commit.
    pub valid_at: Option<TimestampNs>,
}

/// Physical type of a column or a predicate value. Decimal precision is 38,
/// and the scale comes from the predicate or column's schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ValueType {
    Node,
    Int64,
    Float64,
    TimestampNs,
    Decimal128 { scale: DecimalScale },
    Bool,
    Utf8,
}

#[derive(Debug, Clone)]
pub struct PredicateDefinition {
    pub id: PredId,
    pub name: Arc<str>,
    pub value_type: ValueType,
}

#[derive(Debug, Clone)]
pub struct ImmutableTBox {
    pub epoch: SchemaEpoch,
    pub concepts: Arc<[(ConceptId, Arc<str>)]>,
    pub predicates: Arc<[PredicateDefinition]>,
}

/// Snapshot IDs for open-table readers, published together with the schema epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LakeSnapshots {
    pub objects: u64,
    pub stated_facts: u64,
    pub inferred_facts: u64,
}

#[derive(Debug, Clone)]
pub struct SemanticSnapshot {
    pub branch: BranchName,
    pub commit: CommitEpoch,
    pub schema: SchemaEpoch,
    /// Inclusive commit through which this immutable segment set represents the branch.
    pub segment_checkpoint: CommitEpoch,
    pub segments: Arc<[SegmentId]>,
    pub lake: Option<LakeSnapshots>,
}

#[derive(Debug, Clone)]
pub struct ManifestDelta {
    pub expected_head: CommitEpoch,
    pub next: SemanticSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchMeta {
    pub branch: BranchName,
    pub head: CommitEpoch,
}

#[async_trait]
pub trait CatalogControlPlane: Send + Sync {
    /// Immutable six-part model in its versioned wire format. Older TBox-only epochs have no model.
    async fn read_ontology(
        &self,
        _tenant: TenantId,
        _epoch: SchemaEpoch,
    ) -> Result<Option<crate::Bytes>> {
        Ok(None)
    }
    /// Pin the branch head (None) or the latest manifest at or before an epoch.
    /// Its segment set and checkpoint belong to the same transaction view.
    async fn read_manifest(
        &self,
        branch: &BranchName,
        at: Option<CommitEpoch>,
    ) -> Result<SemanticSnapshot>;
    /// Return a schema at the branch head. A tenant mismatch must fail closed.
    fn current_tbox(&self, tenant: TenantId, branch: &BranchName) -> Result<Arc<ImmutableTBox>>;
    /// Publish all manifest references atomically if the expected head still matches.
    async fn commit_manifest(&self, delta: ManifestDelta) -> Result<SemanticSnapshot>;
    /// Create a new name at the source head in the same tenant.
    async fn create_branch(&self, from: &BranchName, name: &BranchName) -> Result<BranchMeta>;
}
