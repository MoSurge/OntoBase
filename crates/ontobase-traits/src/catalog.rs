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

/// Identity of a tenant-qualified branch and a specific published transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchVersion {
    pub branch: BranchName,
    pub generation: u64,
    pub head: CommitEpoch,
    pub schema: SchemaEpoch,
}

#[derive(Debug, Clone)]
pub struct WarmupHint {
    pub view: BranchVersion,
    pub max_segments: usize,
    pub max_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CatalogPermission {
    ListBranches,
    ReadRules,
    DeleteBranch,
    PublishSchema,
    PublishLake,
}

/// Schema-defined inference/constraint clauses in canonical, stable order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum RuleClause {
    TypePredicate(PredId),
    Subclass(ConceptId, ConceptId),
    EquivalentClasses(ConceptId, ConceptId),
    DisjointClasses(ConceptId, ConceptId),
    Subproperty(PredId, PredId),
    EquivalentProperties(PredId, PredId),
    Inverse(PredId, PredId),
    Transitive(PredId),
    Symmetric(PredId),
    Functional(PredId),
    SameAs(PredId),
    Domain(PredId, ConceptId),
    Range(PredId, ConceptId),
    Chain { head: PredId, body: Vec<PredId> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleDiff {
    pub removed: Vec<RuleClause>,
    pub added: Vec<RuleClause>,
}

/// The fingerprint is the exact scheduler program published at this epoch.
#[derive(Debug, Clone)]
pub struct DiffSnapshot {
    pub version: BranchVersion,
    pub rules: [u8; 32],
}

#[async_trait]
pub trait CatalogControlPlane: Send + Sync {
    /// Open only the files in one published authorization domain under explicit resource bounds.
    async fn open_lake_files(
        &self,
        _source: &BranchVersion,
        _domain: [u8; 32],
        _layout: crate::LakeLayout,
        _limits: crate::BundleLimits,
    ) -> Result<Arc<dyn crate::LakeReader>> {
        Err(crate::Error::Unsupported {
            operation: "scoped lake files",
        })
    }
    /// Trusted writer receiving a complete authorized source projection. Publish all references by CAS.
    async fn publish_lake(
        &self,
        _projection: crate::LakeProjection,
    ) -> Result<crate::LakePublication> {
        Err(crate::Error::Unsupported {
            operation: "atomic lake publication",
        })
    }
    async fn inspect_lake(
        &self,
        _source: &BranchVersion,
        _domain: [u8; 32],
    ) -> Result<crate::LakePublication> {
        Err(crate::Error::Unsupported {
            operation: "scoped lake publication",
        })
    }
    /// Trusted catalog boundary. Hosts authorize each operation before exposing its metadata.
    async fn branch_version(&self, _branch: &BranchName) -> Result<BranchVersion> {
        Err(crate::Error::Unsupported {
            operation: "branch identity",
        })
    }
    async fn list_branches(
        &self,
        _tenant: TenantId,
        _after: Option<&str>,
        _limit: usize,
    ) -> Result<Vec<BranchVersion>> {
        Err(crate::Error::Unsupported {
            operation: "list branches",
        })
    }
    async fn delete_branch(&self, _expected: &BranchVersion) -> Result<()> {
        Err(crate::Error::Unsupported {
            operation: "delete branch",
        })
    }
    async fn publish_schema(
        &self,
        _expected: &BranchVersion,
        _ontology: crate::Bytes,
    ) -> Result<SemanticSnapshot> {
        Err(crate::Error::Unsupported {
            operation: "atomic schema publication",
        })
    }
    async fn diff_rules(
        &self,
        _left: &DiffSnapshot,
        _right: &DiffSnapshot,
        _budget: crate::ReasoningBudget,
    ) -> Result<RuleDiff> {
        Err(crate::Error::Unsupported {
            operation: "catalog rule diff",
        })
    }
    /// A best-effort read-only hint. Ignoring it is always safe.
    async fn warmup(&self, _hint: &WarmupHint) -> Result<()> {
        Ok(())
    }
    /// Bounded metadata fetch for a pinned catalog operation. Check size before loading the model.
    async fn read_ontology_bounded(
        &self,
        _source: &BranchVersion,
        _limit: usize,
    ) -> Result<Option<crate::Bytes>> {
        Err(crate::Error::Unsupported {
            operation: "bounded catalog model",
        })
    }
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
