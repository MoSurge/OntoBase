//! Snapshot-pinned graph reads and sealing through the backend-neutral plugins.
use crate::{Direction, SegmentError, SegmentReader, encode_segment, inspect};
use ontobase_id::Value;
use ontobase_traits::*;
use std::{
    collections::{BTreeMap, HashSet},
    future::poll_fn,
    ops::Bound,
    sync::Arc,
};

#[derive(Debug, Clone, Copy)]
pub struct GraphBudget {
    pub max_segments: usize,
    pub max_nodes: usize,
    pub max_edges: usize,
}

fn format_error(e: SegmentError) -> Error {
    Error::Backend {
        operation: "read immutable segment",
        source: Box::new(e),
    }
}
fn invalid(field: &'static str, reason: &str) -> Error {
    Error::InvalidInput {
        field,
        reason: reason.into(),
    }
}
fn limit(count: usize, max: usize) -> Result<()> {
    if count > max {
        Err(invalid(
            "graph budget",
            "operation exceeds the supplied bound",
        ))
    } else {
        Ok(())
    }
}
fn object(f: &FactRecord) -> Result<NodeId> {
    match f.object.decode(None) {
        Ok(Value::Node(id)) => Ok(id),
        _ => Err(invalid("CSR", "edge target must be a node")),
    }
}
type Identity = (u8, NodeId, PredId, NodeId, TimestampNs);
fn identity(f: &FactRecord, target: NodeId) -> Identity {
    (
        f.handle.kind as u8,
        f.subject,
        f.predicate,
        target,
        f.valid.start(),
    )
}
fn active(interval: ValidInterval, at: Option<TimestampNs>) -> bool {
    at.is_none_or(|t| t >= interval.start() && interval.end().is_none_or(|end| t < end))
}

pub struct SnapshotGraph {
    snapshot: SnapshotView,
    node_liveness: BTreeMap<NodeId, bool>,
    segments: Vec<Arc<UnifiedSegment>>,
    overlay: Arc<DeltaAdjacencyView>,
    budget: GraphBudget,
}
impl SnapshotGraph {
    pub async fn open(
        storage: &dyn StorageBackend,
        catalog: &dyn CatalogControlPlane,
        snapshot: SnapshotView,
        budget: GraphBudget,
    ) -> Result<Self> {
        let manifest = catalog
            .read_manifest(&snapshot.branch, Some(snapshot.commit))
            .await?;
        if manifest.branch != snapshot.branch
            || manifest.commit > snapshot.commit
            || manifest.segment_checkpoint > manifest.commit
        {
            return Err(invalid("manifest", "incompatible graph snapshot"));
        }
        limit(manifest.segments.len(), budget.max_segments)?;
        let mut segments = Vec::with_capacity(manifest.segments.len());
        for &id in manifest.segments.iter() {
            let seg = storage.open_segment(id).await?;
            if seg.id != id {
                return Err(invalid("segment", "unexpected content address"));
            }
            if inspect(&seg.contents).map_err(format_error)?.tenant != snapshot.branch.tenant {
                return Err(Error::PermissionDenied);
            }
            segments.push(seg);
        }
        let overlay = storage.l0_delta_overlay(snapshot.clone()).await?;
        if overlay.snapshot != snapshot {
            return Err(invalid("L0", "overlay belongs to a different snapshot"));
        }
        limit(overlay.changes.len(), budget.max_edges)?;
        let node_liveness = storage
            .node_liveness(&snapshot, manifest.segment_checkpoint)
            .await?;
        limit(node_liveness.len(), budget.max_nodes)?;
        Ok(Self {
            node_liveness,
            segments,
            overlay,
            snapshot,
            budget,
        })
    }

    /// Low-level physical graph view, analogous to scan_spo. User-facing traversal uses authorized_neighbors.
    pub fn neighbors(&self, focus: NodeId, direction: Direction) -> Result<Vec<FactRecord>> {
        self.read(focus, direction, None)
    }
    pub async fn authorized_neighbors(
        &self,
        focus: NodeId,
        direction: Direction,
        ctx: &AuthContext,
        security: &dyn SecurityEvaluator,
    ) -> Result<Vec<FactRecord>> {
        if ctx.snapshot != self.snapshot {
            return Err(Error::PermissionDenied);
        }
        let mut masks = Vec::with_capacity(self.segments.len());
        for seg in &self.segments {
            masks.push(security.allowed_ordinals(ctx, seg.id).await?);
        }
        let rows = self.read(focus, direction, Some(&masks))?;
        limit(rows.len(), u32::MAX as usize)?;
        let handles = rows.iter().map(|f| f.handle.clone()).collect::<Vec<_>>();
        let allowed = security.filter_facts(ctx, &handles).await?;
        Ok(rows
            .into_iter()
            .zip(0u32..)
            .filter_map(|(r, i)| allowed.contains(i).then_some(r))
            .collect())
    }
    fn read(
        &self,
        focus: NodeId,
        direction: Direction,
        masks: Option<&[RoaringBitmap]>,
    ) -> Result<Vec<FactRecord>> {
        let readers = self
            .segments
            .iter()
            .map(|s| SegmentReader::open(s).map_err(format_error))
            .collect::<Result<Vec<_>>>()?;
        let mut seen_nodes = BTreeMap::new();
        let mut node_state = |node: NodeId| -> Result<Option<bool>> {
            if let Some(&state) = seen_nodes.get(&node) {
                return Ok(state);
            }
            limit(seen_nodes.len() + 1, self.budget.max_nodes)?;
            let mut state = None;
            let mut allowed = true;
            for (i, r) in readers.iter().enumerate() {
                if let Some(ord) = r.ordinal(node).map_err(format_error)? {
                    let alive = r.is_alive(ord).map_err(format_error)?;
                    if state.is_some_and(|prior| prior != alive) {
                        return Err(invalid(
                            "node bitmap",
                            "inconsistent node liveness across segments",
                        ));
                    }
                    state = Some(alive);
                    allowed &= masks.is_none_or(|all| all[i].contains(ord.0));
                }
            }
            let state = self
                .node_liveness
                .get(&node)
                .copied()
                .or(state)
                .map(|alive| alive && allowed);
            seen_nodes.insert(node, state);
            Ok(state)
        };
        if node_state(focus)? == Some(false) {
            return Ok(Vec::new());
        }
        let mut rows = BTreeMap::<Identity, FactRecord>::new();
        let mut work = self.overlay.changes.len();
        for reader in &readers {
            let Some(ord) = reader.ordinal(focus).map_err(format_error)? else {
                continue;
            };
            for row in reader.neighbors(ord, direction).map_err(format_error)? {
                work = work.saturating_add(1);
                limit(work, self.budget.max_edges)?;
                let f = row.map_err(format_error)?;
                if f.handle.tenant != self.snapshot.branch.tenant {
                    return Err(Error::PermissionDenied);
                }
                if !active(f.valid, self.snapshot.valid_at) {
                    continue;
                }
                let target = object(&f)?;
                let peer = match direction {
                    Direction::Out => target,
                    Direction::In => f.subject,
                };
                match node_state(peer)? {
                    Some(true) => {
                        let key = identity(&f, target);
                        match rows.entry(key) {
                            std::collections::btree_map::Entry::Vacant(slot) => {
                                slot.insert(f);
                            }
                            std::collections::btree_map::Entry::Occupied(slot) => {
                                let prev = slot.get();
                                if prev.handle != f.handle
                                    || prev.valid != f.valid
                                    || prev.confidence != f.confidence
                                    || prev.props_ref != f.props_ref
                                {
                                    return Err(invalid(
                                        "CSR",
                                        "conflicting copies of one sealed edge",
                                    ));
                                }
                            }
                        }
                    }
                    Some(false) => {}
                    None => {
                        return Err(invalid(
                            "cross-segment target",
                            "node is missing from pinned manifest",
                        ));
                    }
                }
            }
        }
        for operation in [ChangeKind::Retract, ChangeKind::Insert] {
            for d in self.overlay.changes.iter().filter(|d| d.kind == operation) {
                if d.handle.tenant != self.snapshot.branch.tenant {
                    return Err(Error::PermissionDenied);
                }
                let (source, peer) = match direction {
                    Direction::Out => (d.subject, d.object),
                    Direction::In => (d.object, d.subject),
                };
                if source != focus || !active(d.valid, self.snapshot.valid_at) {
                    continue;
                }
                let key = (
                    d.handle.kind as u8,
                    d.subject,
                    d.predicate,
                    d.object,
                    d.valid.start(),
                );
                if operation == ChangeKind::Retract {
                    rows.remove(&key);
                } else if node_state(peer)? != Some(false) {
                    rows.insert(
                        key,
                        FactRecord {
                            handle: d.handle.clone(),
                            subject: d.subject,
                            predicate: d.predicate,
                            object: EncodedValue::node(d.object),
                            valid: d.valid,
                            confidence: d.confidence,
                            props_ref: d.props_ref,
                        },
                    );
                }
            }
        }
        Ok(rows.into_values().collect())
    }
}

/// Seal a complete branch graph. Node state changes are explicit; withdrawing an edge
/// never clears either endpoint. Concurrent publication leaves new files unreferenced.
pub async fn seal_graph(
    storage: &dyn StorageBackend,
    catalog: &dyn CatalogControlPlane,
    branch: &BranchName,
    publication: CommitEpoch,
    nodes_per_segment: usize,
    node_states: &[(NodeId, bool)],
    budget: GraphBudget,
) -> Result<SemanticSnapshot> {
    if nodes_per_segment == 0 || nodes_per_segment > 1usize << 31 {
        return Err(invalid(
            "nodes_per_segment",
            "exceeds ordinal capacity or is zero",
        ));
    }
    let mut state = catalog.read_manifest(branch, None).await?;
    let head = state.commit;
    if publication <= head {
        return Err(invalid("publication", "must follow sealed head"));
    }
    let mut nodes = BTreeMap::new();
    let mut fields = BTreeMap::new();
    limit(state.segments.len(), budget.max_segments)?;
    for &id in state.segments.iter() {
        let old = storage.open_segment(id).await?;
        if old.id != id {
            return Err(invalid("segment", "unexpected content address"));
        }
        if !old.contents.starts_with(b"OSEG") {
            // Sprint 2 opaque attachments carry no graph layout. Rebuild their
            // branch's graph from its authoritative SPO snapshot below.
            continue;
        }
        if inspect(&old.contents).map_err(format_error)?.tenant != branch.tenant {
            return Err(Error::PermissionDenied);
        }
        let reader = SegmentReader::open(&old).map_err(format_error)?;
        for field in crate::search_fields::fields(&old)? {
            fields.insert(field.key(), field);
            limit(fields.len(), budget.max_edges)?;
        }
        for n in 0..old.node_count {
            let ord = LocalOrdinal(n);
            let node = reader.node(ord).map_err(format_error)?;
            let alive = reader.is_alive(ord).map_err(format_error)?;
            if nodes.insert(node, alive).is_some_and(|prev| prev != alive) {
                return Err(invalid("node bitmap", "inconsistent node state"));
            }
            limit(nodes.len(), budget.max_nodes)?;
        }
    }
    let view = SnapshotView {
        branch: branch.clone(),
        commit: head,
        valid_at: None,
    };
    match storage.media_delta(&view, state.segment_checkpoint).await {
        Ok(media) => {
            for (node, alive) in media.nodes {
                nodes.insert(node, alive);
            }
            for field in media.fields {
                let key = field.key();
                if field.value.is_some() {
                    nodes.entry(field.fact.subject).or_insert(true);
                    fields.insert(key, field);
                } else {
                    fields.remove(&key);
                }
            }
            limit(fields.len(), budget.max_edges)?;
            limit(nodes.len(), budget.max_nodes)?;
        }
        Err(Error::Unsupported {
            operation: "multimodal overlay",
        }) => {}
        Err(e) => return Err(e),
    }
    let mut seen = HashSet::new();
    for &(node, alive) in node_states {
        if !seen.insert(node) {
            return Err(invalid("node_states", "duplicate node"));
        }
        nodes.insert(node, alive);
        limit(nodes.len(), budget.max_nodes)?;
    }
    let mut scan = storage
        .scan_spo(
            SpoRange {
                start: Bound::Unbounded,
                end: Bound::Unbounded,
            },
            view,
        )
        .await?;
    let mut edges = Vec::new();
    let mut work = 0usize;
    while let Some(row) = poll_fn(|cx| scan.as_mut().poll_next(cx)).await {
        work = work.saturating_add(1);
        limit(work, budget.max_edges)?;
        let f = row?.fact;
        if f.handle.tenant != branch.tenant {
            return Err(Error::PermissionDenied);
        }
        nodes.entry(f.subject).or_insert(true);
        if let Ok(Value::Node(target)) = f.object.decode(None) {
            nodes.entry(target).or_insert(true);
            edges.push((f, target));
        }
        limit(nodes.len(), budget.max_nodes)?;
    }
    let nodes = nodes.into_iter().collect::<Vec<_>>();
    let count = nodes.len().div_ceil(nodes_per_segment);
    limit(count, budget.max_segments)?;
    let mut incident = vec![Vec::new(); count];
    let owner = |id: NodeId| {
        nodes
            .binary_search_by_key(&id, |(n, _)| *n)
            .map(|i| i / nodes_per_segment)
            .map_err(|_| invalid("edge", "missing endpoint"))
    };
    for (f, target) in edges {
        let src = owner(f.subject)?;
        let dst = owner(target)?;
        if src != dst {
            incident[dst].push(f.clone());
        }
        incident[src].push(f);
    }
    let mut ids = Vec::with_capacity(count);
    let mut media = vec![Vec::new(); count];
    for f in fields.into_values() {
        media[owner(f.fact.subject)?].push(f);
    }
    for ((block, facts), fields) in nodes.chunks(nodes_per_segment).zip(incident).zip(media) {
        let segment = encode_segment(branch.tenant, block, &facts).map_err(format_error)?;
        let segment = crate::search_fields::seal(segment, &fields)?;
        storage.import_segment(&segment).await?;
        ids.push(segment.id);
    }
    state.segment_checkpoint = head;
    state.commit = publication;
    state.segments = ids.into();
    catalog
        .commit_manifest(ManifestDelta {
            expected_head: head,
            next: state,
        })
        .await
}
