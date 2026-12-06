use std::{collections::BTreeMap, ops::Bound, pin::Pin, sync::Arc};

use futures_core::Stream;

use crate::{
    BranchName, Bytes, CommitEpoch, EncodedValue, Error, FactHandle, FactKind, NodeId, PredId,
    Result, SnapshotView, TimestampNs, async_trait,
};

/// Content address of an immutable segment. A segment ID never names a mutable shard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SegmentId(pub [u8; 32]);

/// A zero-based position in the immutable segment containing an index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct LocalOrdinal(pub u32);

#[derive(Debug, Clone)]
pub struct UnifiedSegment {
    pub id: SegmentId,
    pub node_count: u32,
    /// May share storage with an mmap, a remote cache entry or an in-memory buffer.
    pub contents: Bytes,
}

impl UnifiedSegment {
    pub fn contains_ordinal(&self, ordinal: LocalOrdinal) -> bool {
        ordinal.0 < self.node_count
    }
}

/// Half-open business-time interval; an absent end denotes an open interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidInterval {
    start: TimestampNs,
    end: Option<TimestampNs>,
}

impl ValidInterval {
    pub const ALL: Self = Self {
        start: TimestampNs(i64::MIN),
        end: None,
    };

    /// One representable nanosecond, including the final i64 timestamp.
    pub fn at(t: TimestampNs) -> Self {
        Self {
            start: t,
            end: t.0.checked_add(1).map(TimestampNs),
        }
    }
    pub fn contains(self, at: TimestampNs) -> bool {
        at >= self.start && self.end.is_none_or(|end| at < end)
    }
    pub fn intersection(self, other: Self) -> Option<Self> {
        let start = self.start.max(other.start);
        let end = match (self.end, other.end) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        end.is_none_or(|t| start < t).then_some(Self { start, end })
    }
    /// Normalize overlapping and adjacent intervals, preserving an unbounded end.
    pub fn union(mut ranges: Vec<Self>) -> Vec<Self> {
        ranges.sort_unstable_by_key(|r| r.start);
        let mut count = 0;
        for i in 0..ranges.len() {
            let current = ranges[i];
            if count > 0 && ranges[count - 1].end.is_none_or(|t| t >= current.start) {
                let prior = &mut ranges[count - 1];
                prior.end = prior.end.zip(current.end).map(|(a, b)| a.max(b));
            } else {
                ranges[count] = current;
                count += 1;
            }
        }
        ranges.truncate(count);
        ranges
    }
    /// Intersect two sorted, disjoint unions in linear time.
    pub fn intersect_unions(left: &[Self], right: &[Self]) -> Vec<Self> {
        let (mut i, mut j) = (0, 0);
        let mut result = Vec::new();
        while let (Some(a), Some(b)) = (left.get(i), right.get(j)) {
            if let Some(span) = a.intersection(*b) {
                result.push(span);
            }
            match (a.end, b.end) {
                (None, None) => break,
                (Some(x), Some(y)) if x == y => {
                    i += 1;
                    j += 1;
                }
                (Some(x), Some(y)) if x < y => i += 1,
                (Some(_), None) => i += 1,
                _ => j += 1,
            }
        }
        result
    }
    pub fn new(start: TimestampNs, end: Option<TimestampNs>) -> Result<Self> {
        if end.is_some_and(|end| end.0 <= start.0) {
            return Err(Error::InvalidInput {
                field: "valid_end",
                reason: "must follow valid_start".into(),
            });
        }
        Ok(Self { start, end })
    }

    pub fn start(self) -> TimestampNs {
        self.start
    }

    pub fn end(self) -> Option<TimestampNs> {
        self.end
    }
}

#[derive(Debug, Clone)]
pub struct FactRecord {
    pub handle: FactHandle,
    pub subject: NodeId,
    pub predicate: PredId,
    pub object: EncodedValue,
    pub valid: ValidInterval,
    pub confidence: Confidence,
    pub props_ref: Option<PropsRef>,
}

/// An IEEE 754 binary16 confidence score in the closed unit interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(transparent)]
pub struct Confidence(u16);

impl Confidence {
    pub const ONE: Self = Self(0x3c00);
    pub fn from_bits(bits: u16) -> Result<Self> {
        match bits {
            0x0000..=0x3c00 => Ok(Self(bits)),
            0x8000 => Ok(Self(0)),
            _ => Err(Error::InvalidInput {
                field: "confidence",
                reason: "must be a finite binary16 value between zero and one".into(),
            }),
        }
    }

    pub fn to_bits(self) -> u16 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Insert,
    Retract,
}

#[derive(Debug, Clone)]
pub struct FactChange {
    pub kind: ChangeKind,
    pub fact: FactRecord,
}

#[derive(Debug, Clone, Default)]
pub struct WriteBatch {
    pub changes: Vec<FactChange>,
    /// Immutable property blocks to publish atomically with these changes.
    pub properties: Vec<PropertyBlock>,
}

/// An immutable side-property block identifier scoped to a tenant and branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct PropsRef(pub u64);

/// Opaque per-field payloads keyed by their 4-byte predicate ID.
#[derive(Debug, Clone)]
pub struct PropertyBlock {
    pub id: PropsRef,
    pub fields: BTreeMap<PredId, Bytes>,
}

#[derive(Debug, Clone)]
pub struct WriteOptions {
    pub branch: BranchName,
    pub expected_head: Option<CommitEpoch>,
}

#[derive(Debug, Clone)]
pub struct SpoKey {
    pub kind: FactKind,
    pub subject: NodeId,
    pub predicate: PredId,
    pub object: EncodedValue,
}

#[derive(Debug, Clone)]
pub struct SpoRange {
    pub start: Bound<SpoKey>,
    pub end: Bound<SpoKey>,
}

/// An ordered (object, subject) range within one indexed predicate and fact kind.
#[derive(Debug, Clone)]
pub struct PosRange {
    pub kind: FactKind,
    pub predicate: PredId,
    pub start: Bound<(EncodedValue, NodeId)>,
    pub end: Bound<(EncodedValue, NodeId)>,
}

/// An ordered (subject, predicate) range within one object and fact kind.
#[derive(Debug, Clone)]
pub struct OspRange {
    pub kind: FactKind,
    pub object: EncodedValue,
    pub start: Bound<(NodeId, PredId)>,
    pub end: Bound<(NodeId, PredId)>,
}

/// A visible fact version retains its original transaction time when read at a later snapshot.
#[derive(Debug, Clone)]
pub struct CommittedFact {
    pub fact: FactRecord,
    pub committed_at: CommitEpoch,
}

/// Ordered, demand-driven rows visible in the supplied snapshot. A read can
/// still fail after the backend has returned a stream.
pub type FactStream = Pin<Box<dyn Stream<Item = Result<CommittedFact>> + Send>>;

#[derive(Debug, Clone)]
pub struct EdgeDelta {
    pub kind: ChangeKind,
    pub subject: NodeId,
    pub predicate: PredId,
    pub object: NodeId,
    pub handle: FactHandle,
    pub valid: ValidInterval,
    pub confidence: Confidence,
    pub props_ref: Option<PropsRef>,
}

/// Net hot-edge additions and retractions pinned to exactly one read view.
#[derive(Debug, Clone)]
pub struct DeltaAdjacencyView {
    pub snapshot: SnapshotView,
    pub changes: Arc<[EdgeDelta]>,
}

#[derive(Debug, Clone, Copy)]
pub struct CompactionOptions {
    /// Initial target for level-zero runs. Levels grow by a factor of two.
    pub target_segment_bytes: usize,
    pub max_nodes: usize,
    pub max_edges: usize,
    pub max_changes: usize,
}
impl Default for CompactionOptions {
    fn default() -> Self {
        Self {
            target_segment_bytes: 16 * 1024 * 1024,
            max_nodes: 10_000_000,
            max_edges: 50_000_000,
            max_changes: 10_000_000,
        }
    }
}

#[derive(Debug)]
pub struct CompactionReport {
    pub snapshot: crate::SemanticSnapshot,
    pub read_segments: usize,
    pub written_segments: usize,
    pub reused_segments: usize,
    /// True for the one-time bootstrap of a legacy journal or uncertified set.
    pub migrated: bool,
}

/// Snapshot-relative evidence required to publish or disclose protected facts
/// through the v0.3 interfaces. Each reader is mandatory, including on an
/// empty branch. Absence for a particular ID is meaningful only after lookup.
#[async_trait]
pub trait ProtectedEvidenceV1: Send + Sync {
    async fn lineage(
        &self,
        view: &SnapshotView,
        ids: &[crate::FactId],
    ) -> Result<Vec<Vec<crate::ExtractionSupport>>>;

    async fn descriptors(
        &self,
        view: &SnapshotView,
        ids: &[crate::FactId],
    ) -> Result<Vec<Option<Bytes>>>;

    async fn witnesses(
        &self,
        view: &SnapshotView,
        ids: &[crate::FactId],
    ) -> Result<Vec<crate::FactRecord>>;
}

impl dyn ProtectedEvidenceV1 + '_ {
    /// Empty, snapshot-bound requests exercise each reader before a write or
    /// scan can expose a row. A partial implementation must propagate refusal.
    pub async fn check_snapshot(&self, view: &SnapshotView) -> Result<()> {
        self.check_ids(view, &[]).await
    }
    /// Check the same group on the actual IDs prior to durable admission.
    pub async fn check_ids(&self, view: &SnapshotView, ids: &[crate::FactId]) -> Result<()> {
        self.checked_lineage(view, ids).await.map(|_| ())
    }

    /// Read the actual rows through the negotiated providers before treating
    /// an empty lineage as an ordinary root at this snapshot.
    pub async fn checked_lineage(
        &self,
        view: &SnapshotView,
        ids: &[crate::FactId],
    ) -> Result<Vec<Vec<crate::ExtractionSupport>>> {
        let rows = self.lineage(view, ids).await?;
        let meta = self.descriptors(view, ids).await?;
        let witnesses = self.witnesses(view, ids).await?;
        let requested: std::collections::BTreeSet<_> = ids.iter().copied().collect();
        if rows.len() != ids.len()
            || meta.len() != ids.len()
            || witnesses.iter().any(|r| {
                !requested.contains(&r.handle.id)
                    || r.handle.tenant != view.branch.tenant
                    || r.handle.kind != FactKind::Stated
            })
        {
            return Err(Error::PermissionDenied);
        }
        Ok(rows)
    }
}

#[async_trait]
pub trait StorageBackend: Send + Sync {
    /// Negotiate all three protected readers as a group before a v0.3 scan
    /// or RDF write. Existing v0.2 callers retain their original methods.
    fn protected_evidence_v1(&self) -> Result<&dyn ProtectedEvidenceV1> {
        Err(Error::Unsupported {
            operation: "protected evidence v1",
        })
    }
    /// Trusted executor input, after SecurityEvaluator::authorize_rdf_scope.
    /// Produces namespace/tag-scoped Stated rows lazily at the pinned commit.
    async fn rdf_scope_candidates(&self, _ctx: &crate::AuthContext) -> Result<FactStream> {
        Err(crate::Error::Unsupported {
            operation: "RDF scoped roots",
        })
    }
    /// Look up a caller-scoped, RDF-only write receipt after authenticating the caller.
    async fn lookup_rdf_receipt(
        &self,
        _key: &crate::ActionReceiptKey,
        _hash: [u8; 32],
    ) -> Result<Option<crate::ActionReceipt>> {
        Err(Error::Unsupported {
            operation: "RDF assertion receipt",
        })
    }
    /// Trusted producer. Publish assertion members, vocabulary, journal, format gate and receipt atomically.
    async fn commit_rdf(&self, _request: crate::RdfCommit) -> Result<crate::ActionReceipt> {
        Err(Error::Unsupported {
            operation: "atomic RDF members",
        })
    }
    /// Independent member edges stay journal-backed across native graph compactions.
    /// A backend supporting assertion writes must implement this bounded snapshot read.
    async fn rdf_graph_edges(
        &self,
        _view: &SnapshotView,
        _max_rows: usize,
    ) -> Result<Vec<EdgeDelta>> {
        Err(Error::Unsupported {
            operation: "independent RDF adjacency",
        })
    }
    async fn rdf_node_liveness(
        &self,
        _view: &SnapshotView,
        _after: CommitEpoch,
        _nodes: &[NodeId],
    ) -> Result<std::collections::BTreeMap<NodeId, bool>> {
        Err(Error::Unsupported {
            operation: "scoped node liveness",
        })
    }
    /// Trusted internal lookup. Authorize each member at this snapshot before disclosure.
    async fn rdf_members(
        &self,
        _view: &SnapshotView,
        _ids: &[crate::FactId],
    ) -> Result<Vec<Option<crate::RdfMemberChange>>> {
        Err(Error::Unsupported {
            operation: "RDF member lookup",
        })
    }
    async fn next_rdf_stated_commit(
        &self,
        _branch: &BranchName,
        _after: Option<CommitEpoch>,
        _through: CommitEpoch,
    ) -> Result<Option<crate::RdfStatedCommit>> {
        Err(Error::Unsupported {
            operation: "RDF source journal",
        })
    }
    /// Retain the immutable, already acknowledged producer sample separately
    /// from ABox state. Only a host-bound input adapter uses this interface.
    async fn retain_stream_input(
        &self,
        _source: &crate::BranchVersion,
        _partition: [u8; 32],
        _sequence: u64,
        _record: Bytes,
    ) -> Result<()> {
        Err(Error::Unsupported {
            operation: "self-contained stream input",
        })
    }
    async fn retained_stream_input(
        &self,
        _source: &crate::BranchVersion,
        _partition: [u8; 32],
        _sequence: u64,
    ) -> Result<Option<Bytes>> {
        Err(Error::Unsupported {
            operation: "self-contained stream input",
        })
    }
    /// Aligned immutable tier descriptors visible at E. Older backends cannot
    /// create memory records. Implementations admitting them must override.
    async fn memory_descriptors(
        &self,
        _view: &SnapshotView,
        ids: &[crate::FactId],
    ) -> Result<Vec<Option<Bytes>>> {
        Ok(vec![None; ids.len()])
    }
    /// Trusted host only. Returns the last interval, including a closed one.
    async fn memory_slot(
        &self,
        _view: &SnapshotView,
        _slot: crate::MemorySlot,
    ) -> Result<Option<FactRecord>> {
        Err(Error::Unsupported {
            operation: "managed memory slot",
        })
    }
    /// Internal lineage candidates only; each target and every live proof
    /// premise still require authorization at the requested snapshot.
    async fn memory_dependents(
        &self,
        _view: &SnapshotView,
        _source: crate::FactId,
        _limit: usize,
    ) -> Result<Vec<crate::FactId>> {
        Err(Error::Unsupported {
            operation: "memory reverse lineage",
        })
    }
    async fn lookup_memory_receipt(
        &self,
        _key: &crate::ActionReceiptKey,
        _request_hash: [u8; 32],
    ) -> Result<Option<crate::ActionReceipt>> {
        Err(Error::Unsupported {
            operation: "read memory receipt",
        })
    }
    async fn commit_memory(&self, _req: crate::MemoryCommit) -> Result<crate::ActionReceipt> {
        Err(Error::Unsupported {
            operation: "atomic memory commit",
        })
    }
    async fn memory_checkpoint(
        &self,
        _branch: &crate::BranchVersion,
        _key: &[u8],
    ) -> Result<Option<crate::MemoryCheckpoint>> {
        Err(Error::Unsupported {
            operation: "read memory checkpoint",
        })
    }
    /// Control-only durable CAS. Does not advance the Stated head or trigger L2.
    async fn checkpoint_memory(
        &self,
        _branch: &crate::BranchVersion,
        _lease: &crate::WriteLease,
        _update: crate::MemoryCheckpointUpdate,
    ) -> Result<()> {
        Err(Error::Unsupported {
            operation: "write memory checkpoint",
        })
    }
    /// Resolve immutable source links at this commit. Backends without extraction
    /// writes have no such links. Empty inner sets denote ordinary Stated roots.
    async fn extraction_supports(
        &self,
        _view: &SnapshotView,
        ids: &[crate::FactId],
    ) -> Result<Vec<Vec<crate::ExtractionSupport>>> {
        Ok(vec![Vec::new(); ids.len()])
    }
    async fn extraction_sources(
        &self,
        view: &SnapshotView,
        ids: &[crate::FactId],
    ) -> Result<Vec<Vec<crate::ExtractionSource>>> {
        Ok(self
            .extraction_supports(view, ids)
            .await?
            .into_iter()
            .map(|proofs| proofs.into_iter().map(|p| p.source).collect())
            .collect())
    }
    /// Read potential Stated roots for stored decision witnesses. Results require authorization.
    async fn decision_facts(
        &self,
        _view: &SnapshotView,
        _ids: &[crate::FactId],
    ) -> Result<Vec<FactRecord>> {
        Err(Error::Unsupported {
            operation: "extraction decision witnesses",
        })
    }
    /// Dictionary, lineage, business facts and the receipt must publish in one fenced batch.
    async fn commit_extraction(
        &self,
        _request: crate::ExtractionCommit,
    ) -> Result<crate::ActionReceipt> {
        Err(Error::Unsupported {
            operation: "atomic extraction",
        })
    }
    /// Issuing a newer lease fences all earlier holders of this branch.
    async fn acquire_write_lease(
        &self,
        _version: &crate::BranchVersion,
        _ttl: std::time::Duration,
    ) -> Result<crate::WriteLease> {
        Err(Error::Unsupported {
            operation: "write lease",
        })
    }
    async fn apply_conditional(
        &self,
        _writes: WriteBatch,
        _media: crate::MediaBatch,
        _lease: &crate::WriteLease,
        _expected: CommitEpoch,
    ) -> Result<CommitEpoch> {
        Err(Error::Unsupported {
            operation: "fenced write",
        })
    }
    /// Derive the closed set of objects from the specified source snapshot.
    async fn export_bundle(
        &self,
        _source: &crate::BranchVersion,
        _limits: crate::BundleLimits,
    ) -> Result<crate::BundleManifest> {
        Err(Error::Unsupported {
            operation: "export bundle",
        })
    }
    /// Read a bounded portion of a declared content-addressed component.
    async fn read_bundle_chunk(
        &self,
        _source: &crate::BranchVersion,
        _object: &crate::BundleObject,
        _offset: u64,
        _length: u32,
    ) -> Result<Bytes> {
        Err(Error::Unsupported {
            operation: "read bundle chunk",
        })
    }
    /// Stage an invisible chunk under a manifest digest. Identical retries are idempotent.
    async fn stage_bundle_chunk(
        &self,
        _target: &crate::BranchVersion,
        _manifest: &crate::BundleManifest,
        _chunk: crate::BundleChunk,
        _limits: crate::BundleLimits,
    ) -> Result<()> {
        Err(Error::Unsupported {
            operation: "stage bundle chunk",
        })
    }
    /// Verify contents, source coverage and cross-object references before publishing by CAS.
    async fn import_bundle(
        &self,
        _target: &crate::BranchVersion,
        _manifest: &crate::BundleManifest,
        _limits: crate::BundleLimits,
    ) -> Result<crate::SemanticSnapshot> {
        Err(Error::Unsupported {
            operation: "import bundle",
        })
    }
    /// Restore under a host-issued fencing capability and a caller-scoped replay key.
    async fn lookup_bundle_import(
        &self,
        _target: &crate::BranchVersion,
        _root: [u8; 32],
        _key: &str,
    ) -> Result<Option<crate::SemanticSnapshot>> {
        Err(Error::Unsupported {
            operation: "bundle import receipt",
        })
    }
    async fn import_bundle_fenced(
        &self,
        _target: &crate::BranchVersion,
        _manifest: &crate::BundleManifest,
        _limits: crate::BundleLimits,
        _lease: &crate::WriteLease,
        _idempotency_key: &str,
    ) -> Result<crate::SemanticSnapshot> {
        Err(Error::Unsupported {
            operation: "fenced bundle import",
        })
    }
    /// Read an exact-parameter replay, or return IdempotencyConflict if the key
    /// is bound to another digest. A cancelled restore can replay a prior commit.
    async fn import_bundle_controlled(
        &self,
        _target: &crate::BranchVersion,
        _manifest: &crate::BundleManifest,
        _limits: crate::BundleLimits,
        _lease: &crate::WriteLease,
        _idempotency_key: &str,
        _control: &crate::ActionControl,
    ) -> Result<crate::SemanticSnapshot> {
        Err(Error::Unsupported {
            operation: "cancellable fenced bundle import",
        })
    }
    /// Read an exact-parameter replay, or return IdempotencyConflict if the key
    /// is bound to a different digest. Older backends fail closed for actions.
    async fn lookup_action_receipt(
        &self,
        _key: &crate::ActionReceiptKey,
        _request_hash: [u8; 32],
    ) -> Result<Option<crate::ActionReceipt>> {
        Err(Error::Unsupported {
            operation: "action receipts",
        })
    }

    /// Replay takes precedence over head CAS. A fresh commit validates SHACL
    /// and publishes all effects and its receipt in one durable transaction.
    /// Reject guest-selected IDs that name another Stated triple or an Inferred
    /// identity anywhere in this branch's history, including retracted rows.
    /// Receipt-only actions retain the current source epoch.
    async fn commit_action(&self, _action: crate::ActionCommit) -> Result<crate::ActionReceipt> {
        Err(Error::Unsupported {
            operation: "atomic action commit",
        })
    }

    /// Verify that this snapshot's Stated scans include every asserted fact,
    /// including any segment-only imports. Required for complete L1 rewrites.
    async fn check_stated_snapshot(&self, _view: &SnapshotView) -> Result<()> {
        Err(Error::Unsupported {
            operation: "complete stated snapshot",
        })
    }
    /// Verify complete Stated coverage without persisting a certificate or touching fact rows.
    async fn check_stated_snapshot_readonly(&self, _view: &SnapshotView) -> Result<()> {
        Err(Error::Unsupported {
            operation: "read-only stated coverage",
        })
    }
    /// First real source commit in (after, through], including the branch baseline
    /// when after is None. Return Unsupported if source coverage cannot be certified.
    async fn next_stated_commit(
        &self,
        _branch: &BranchName,
        _after: Option<CommitEpoch>,
        _through: CommitEpoch,
    ) -> Result<Option<crate::StatedCommit>> {
        Err(Error::Unsupported {
            operation: "stated commit journal",
        })
    }

    /// Latest complete checkpoint at or before the requested epoch (None selects the head).
    async fn entailed_checkpoint(
        &self,
        _branch: &BranchName,
        _at: Option<CommitEpoch>,
    ) -> Result<Option<crate::EntailedCheckpoint>> {
        Err(Error::Unsupported {
            operation: "entailed checkpoint",
        })
    }

    /// Trusted reasoner write. Atomically CAS the watermark, inference delta and
    /// recovery state at the existing source epoch. The first publication must be
    /// a complete baseline. Subsequent writes consume one actual source commit.
    async fn publish_entailed(
        &self,
        _branch: &BranchName,
        _expected: Option<CommitEpoch>,
        _checkpoint: crate::EntailedCheckpoint,
        _changes: Vec<FactChange>,
    ) -> Result<()> {
        Err(Error::Unsupported {
            operation: "entailed publication",
        })
    }

    /// Trusted internal projection. A user-facing caller must authorize one
    /// complete supporting proof under this same snapshot before disclosure.
    async fn inferred_facts(&self, _view: SnapshotView) -> Result<Vec<FactRecord>> {
        Err(Error::Unsupported {
            operation: "inferred snapshot",
        })
    }
    /// Seal changes through a pinned head and atomically publish the resulting segment set.
    async fn compact(
        &self,
        _branch: &BranchName,
        _options: CompactionOptions,
    ) -> Result<CompactionReport> {
        Err(Error::Unsupported {
            operation: "incremental segment compaction",
        })
    }
    /// Publish graph and search-field changes under the same commit.
    async fn apply_multimodal_v2(
        &self,
        writes: WriteBatch,
        media: crate::media_v2::MediaBatch,
        opts: WriteOptions,
    ) -> Result<CommitEpoch> {
        let fields = media
            .fields
            .into_iter()
            .map(TryInto::try_into)
            .collect::<Result<_>>()?;
        self.apply_multimodal(
            writes,
            crate::MediaBatch {
                nodes: media.nodes,
                fields,
            },
            opts,
        )
        .await
    }

    async fn apply_multimodal(
        &self,
        writes: WriteBatch,
        media: crate::MediaBatch,
        opts: WriteOptions,
    ) -> Result<CommitEpoch> {
        if media.nodes.is_empty() && media.fields.is_empty() {
            return self.apply_batch(writes, opts).await;
        }
        Err(Error::Unsupported {
            operation: "multimodal writes",
        })
    }
    /// Node and field versions since the segment checkpoint, in commit order.
    async fn media_delta(
        &self,
        _view: &SnapshotView,
        _checkpoint: CommitEpoch,
    ) -> Result<crate::MediaBatch> {
        Err(Error::Unsupported {
            operation: "multimodal overlay",
        })
    }
    /// Full modality and model identity for unsealed field versions.
    async fn media_delta_v2(
        &self,
        view: &SnapshotView,
        checkpoint: CommitEpoch,
    ) -> Result<crate::media_v2::MediaBatch> {
        self.media_delta(view, checkpoint).await.map(Into::into)
    }
    /// Internal only: access after the caller has authorized a field of this
    /// slot at this snapshot. Bytes fix the projection coefficients used by L0.
    async fn media_slot_definition(
        &self,
        _view: &SnapshotView,
        _predicate: PredId,
        _model_id: u32,
        _modality: crate::media_v2::Modality,
    ) -> Result<Option<crate::Bytes>> {
        Err(Error::Unsupported {
            operation: "extended media slot definition",
        })
    }
    /// Graph-only plugins derive liveness entirely from the immutable bitmap.
    async fn node_liveness(
        &self,
        view: &SnapshotView,
        checkpoint: CommitEpoch,
    ) -> Result<BTreeMap<NodeId, bool>> {
        match self.media_delta(view, checkpoint).await {
            Ok(batch) => Ok(batch.nodes.into_iter().collect()),
            Err(Error::Unsupported {
                operation: "multimodal overlay",
            }) => Ok(BTreeMap::new()),
            Err(error) => Err(error),
        }
    }
    /// Commit the entire batch atomically; a failed write leaves the head unchanged.
    async fn apply_batch(&self, batch: WriteBatch, opts: WriteOptions) -> Result<CommitEpoch>;
    async fn scan_spo(&self, range: SpoRange, snapshot: SnapshotView) -> Result<FactStream>;
    /// Returns `Error::PosIndexDisabled` if the predicate is outside the indexed set.
    async fn scan_pos(&self, range: PosRange, snapshot: SnapshotView) -> Result<FactStream>;
    async fn scan_osp(&self, range: OspRange, snapshot: SnapshotView) -> Result<FactStream>;
    /// A missing or invisible block yields NotFound. A missing field in a visible block yields None.
    async fn read_property(
        &self,
        reference: PropsRef,
        field: PredId,
        snapshot: SnapshotView,
    ) -> Result<Option<Bytes>>;
    /// Intern a UTF-8 value in this branch's durable 0x30 dictionary.
    async fn intern_text(&self, branch: &BranchName, text: &str) -> Result<u64>;
    /// Return one stable ID per input in order, including repeated inputs.
    /// Backends may override this to commit atomically. The default can persist
    /// a prefix if an individual insertion fails.
    async fn intern_texts(&self, branch: &BranchName, texts: &[&str]) -> Result<Vec<u64>> {
        let mut ids = Vec::with_capacity(texts.len());
        for &text in texts {
            ids.push(self.intern_text(branch, text).await?);
        }
        Ok(ids)
    }
    /// Resolve a previously authorized object under an explicit scratch-memory bound.
    async fn resolve_text_bounded(
        &self,
        _view: &SnapshotView,
        _id: u64,
        _max_bytes: usize,
    ) -> Result<String> {
        Err(Error::Unsupported {
            operation: "bounded dictionary lookup",
        })
    }
    async fn resolve_text(&self, branch: &BranchName, id: u64) -> Result<String>;
    /// Find an existing dictionary ID without inserting a row. RDF inverse
    /// paths use this to include both physical encodings of short UTF-8 terms.
    async fn lookup_text_id(&self, _branch: &BranchName, _text: &str) -> Result<Option<u64>> {
        Err(Error::Unsupported {
            operation: "dictionary text lookup",
        })
    }
    async fn open_segment(&self, seg_id: SegmentId) -> Result<Arc<UnifiedSegment>>;
    /// Validate and durably install a content-addressed immutable segment before catalog publication.
    async fn import_segment(&self, _segment: &UnifiedSegment) -> Result<()> {
        Err(Error::Unsupported {
            operation: "segment import",
        })
    }
    /// Capture unflushed graph changes for the same snapshot used to read immutable segments.
    async fn l0_delta_overlay(&self, snapshot: SnapshotView) -> Result<Arc<DeltaAdjacencyView>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validity_can_be_open_but_must_have_positive_duration() {
        let start = TimestampNs(-10);
        assert!(ValidInterval::new(start, None).is_ok());
        assert!(ValidInterval::new(start, Some(TimestampNs(0))).is_ok());
        assert!(ValidInterval::new(start, Some(start)).is_err());
        assert!(ValidInterval::new(start, Some(TimestampNs(-11))).is_err());
    }

    #[test]
    fn confidence_accepts_only_unit_binary16_scores() {
        assert_eq!(Confidence::from_bits(0x8000).unwrap().to_bits(), 0);
        for bits in [0, 1, 0x3800, 0x3c00] {
            assert_eq!(Confidence::from_bits(bits).unwrap().to_bits(), bits);
        }
        for bits in [0x3c01, 0xbc00, 0x7c00, 0x7e01] {
            assert!(Confidence::from_bits(bits).is_err());
        }
    }
}
