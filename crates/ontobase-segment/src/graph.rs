//! Snapshot-pinned graph reads and sealing through the backend-neutral plugins.
use crate::{
    Direction, SegmentError, SegmentReader, encode_segment, inspect, reader::DegreeSynopsis,
};
use ontobase_id::Value;
use ontobase_traits::*;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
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
type Identity = (u8, NodeId, PredId, NodeId, TimestampNs, Option<FactId>);
fn identity(f: &FactRecord, target: NodeId) -> Identity {
    (
        f.handle.kind as u8,
        f.subject,
        f.predicate,
        target,
        f.valid.start(),
        None,
    )
}
fn active(interval: ValidInterval, at: Option<TimestampNs>) -> bool {
    at.is_none_or(|t| t >= interval.start() && interval.end().is_none_or(|end| t < end))
}

pub struct SnapshotGraph {
    snapshot: SnapshotView,
    node_liveness: BTreeMap<NodeId, bool>,
    segments: Vec<Arc<UnifiedSegment>>,
    degrees: Vec<DegreeSynopsis>,
    overlay: Arc<DeltaAdjacencyView>,
    native_edges: usize,
    outgoing: BTreeMap<NodeId, Vec<usize>>,
    incoming: BTreeMap<NodeId, Vec<usize>>,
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
        Self::open_manifest(storage, &manifest, snapshot, budget).await
    }

    /// Open an already pinned manifest without resolving the branch head again.
    pub async fn open_manifest(
        storage: &dyn StorageBackend,
        manifest: &SemanticSnapshot,
        snapshot: SnapshotView,
        budget: GraphBudget,
    ) -> Result<Self> {
        if manifest.branch != snapshot.branch
            || manifest.commit > snapshot.commit
            || manifest.segment_checkpoint > manifest.commit
        {
            return Err(invalid("manifest", "incompatible graph snapshot"));
        }
        limit(manifest.segments.len(), budget.max_segments)?;
        let mut segments = Vec::with_capacity(manifest.segments.len());
        let mut degrees = Vec::with_capacity(manifest.segments.len());
        for &id in manifest.segments.iter() {
            let seg = storage.open_segment(id).await?;
            if seg.id != id {
                return Err(invalid("segment", "unexpected content address"));
            }
            let reader = SegmentReader::open(&seg).map_err(format_error)?;
            if reader.header().tenant != snapshot.branch.tenant {
                return Err(Error::PermissionDenied);
            }
            degrees.push(reader.degree_synopsis());
            segments.push(seg);
        }
        let overlay = storage.l0_delta_overlay(snapshot.clone()).await?;
        if overlay.snapshot != snapshot {
            return Err(invalid("L0", "overlay belongs to a different snapshot"));
        }
        limit(overlay.changes.len(), budget.max_edges)?;
        let native_edges = overlay.changes.len();
        let overlay = match storage
            .rdf_graph_edges(&snapshot, budget.max_edges - native_edges)
            .await
        {
            Ok(members) if !members.is_empty() => {
                limit(native_edges.saturating_add(members.len()), budget.max_edges)?;
                let changes = overlay.changes.iter().cloned().chain(members).collect();
                Arc::new(DeltaAdjacencyView {
                    snapshot: snapshot.clone(),
                    changes,
                })
            }
            Ok(_)
            | Err(Error::Unsupported {
                operation: "independent RDF adjacency",
            }) => overlay,
            Err(e) => return Err(e),
        };
        let mut outgoing = BTreeMap::<_, Vec<_>>::new();
        let mut incoming = BTreeMap::<_, Vec<_>>::new();
        for (i, edge) in overlay.changes.iter().enumerate() {
            if edge.handle.tenant != snapshot.branch.tenant {
                return Err(Error::PermissionDenied);
            }
            outgoing.entry(edge.subject).or_default().push(i);
            incoming.entry(edge.object).or_default().push(i);
        }
        let node_liveness = storage
            .node_liveness(&snapshot, manifest.segment_checkpoint)
            .await?;
        limit(node_liveness.len(), budget.max_nodes)?;
        Ok(Self {
            degrees,
            native_edges,
            outgoing,
            incoming,
            node_liveness,
            segments,
            overlay,
            snapshot,
            budget,
        })
    }

    /// Low-level physical graph view, analogous to scan_spo. User-facing traversal uses authorized_neighbors.
    pub fn neighbors(&self, focus: NodeId, direction: Direction) -> Result<Vec<FactRecord>> {
        self.read(focus, direction, None, &mut |_| Ok(()))
    }
    pub async fn authorized_neighbors(
        &self,
        focus: NodeId,
        direction: Direction,
        ctx: &AuthContext,
        security: &dyn SecurityEvaluator,
    ) -> Result<Vec<FactRecord>> {
        let masks = self.masks(ctx, security).await?;
        let rows = self.read(focus, direction, Some(&masks), &mut |_| Ok(()))?;
        if let Some(at) = ctx.snapshot.valid_at {
            let mut visible = Self::filter(rows, ctx, security).await?;
            for row in &mut visible {
                row.valid = ValidInterval::at(at);
            }
            return Ok(visible);
        }
        let handles = rows
            .iter()
            .map(|row| row.handle.clone())
            .collect::<Vec<_>>();
        let grants = security
            .historical_grants(ctx, &handles)
            .await?
            .into_rows(rows.len())?;
        let mut result = Vec::new();
        for (row, intervals) in rows.into_iter().zip(grants) {
            for grant in intervals {
                if let Some(valid) = row.valid.intersection(grant) {
                    limit(result.len().saturating_add(1), self.budget.max_edges)?;
                    result.push(FactRecord {
                        valid,
                        ..row.clone()
                    });
                }
            }
        }
        Ok(result)
    }
    async fn masks(
        &self,
        ctx: &AuthContext,
        security: &dyn SecurityEvaluator,
    ) -> Result<Vec<RoaringBitmap>> {
        if ctx.snapshot != self.snapshot {
            return Err(Error::PermissionDenied);
        }
        let mut masks = Vec::with_capacity(self.segments.len());
        for seg in &self.segments {
            masks.push(security.allowed_ordinals(ctx, seg.id).await?);
        }
        Ok(masks)
    }
    async fn filter(
        rows: Vec<FactRecord>,
        ctx: &AuthContext,
        security: &dyn SecurityEvaluator,
    ) -> Result<Vec<FactRecord>> {
        limit(rows.len(), u32::MAX as usize)?;
        let handles = rows.iter().map(|f| f.handle.clone()).collect::<Vec<_>>();
        let allowed = security.filter_facts(ctx, &handles).await?;
        if allowed.max().is_some_and(|i| i as usize >= rows.len()) {
            return Err(Error::PermissionDenied);
        }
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
        charge: &mut dyn FnMut(usize) -> Result<()>,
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
        let deltas = self.deltas(focus, direction);
        let mut work = deltas.len();
        charge(work)?;
        for reader in &readers {
            let Some(ord) = reader.ordinal(focus).map_err(format_error)? else {
                continue;
            };
            for row in reader.neighbors(ord, direction).map_err(format_error)? {
                charge(1)?;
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
            for (i, d) in deltas
                .iter()
                .map(|&i| (i, &self.overlay.changes[i]))
                .filter(|(_, d)| d.kind == operation)
            {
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
                    (i >= self.native_edges).then_some(d.handle.id),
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
    fn deltas(&self, focus: NodeId, direction: Direction) -> &[usize] {
        let index = match direction {
            Direction::Out => &self.outgoing,
            Direction::In => &self.incoming,
        };
        index.get(&focus).map_or(&[], Vec::as_slice)
    }
    pub async fn authorize(
        self: &Arc<Self>,
        ctx: AuthContext,
        security: Arc<dyn SecurityEvaluator>,
    ) -> Result<AuthorizedGraph> {
        let masks = self.masks(&ctx, security.as_ref()).await?;
        Ok(AuthorizedGraph {
            graph: self.clone(),
            ctx,
            security,
            masks,
        })
    }
}

/// A transaction view and the segment ordinal grants for exactly one caller.
pub struct AuthorizedGraph {
    graph: Arc<SnapshotGraph>,
    ctx: AuthContext,
    security: Arc<dyn SecurityEvaluator>,
    masks: Vec<RoaringBitmap>,
}

impl AuthorizedGraph {
    /// A hot-only node has no segment ordinal. For sealed nodes the segment
    /// grant and the latest explicit liveness bit must both permit the read.
    fn node_visible(&self, node: NodeId) -> Result<bool> {
        self.visible_with(node, &self.masks)
    }
    fn visible_with(&self, node: NodeId, masks: &[RoaringBitmap]) -> Result<bool> {
        let mut alive = None;
        for (segment, mask) in self.graph.segments.iter().zip(masks) {
            let reader = SegmentReader::open(segment).map_err(format_error)?;
            if let Some(ord) = reader.ordinal(node).map_err(format_error)? {
                if !mask.contains(ord.0) {
                    return Ok(false);
                }
                let bit = reader.is_alive(ord).map_err(format_error)?;
                if alive.replace(bit).is_some_and(|prior| prior != bit) {
                    return Err(invalid("node bitmap", "inconsistent node liveness"));
                }
            }
        }
        Ok(self
            .graph
            .node_liveness
            .get(&node)
            .copied()
            .or(alive)
            .unwrap_or(true))
    }
    fn check_context(&self, ctx: &AuthContext) -> Result<()> {
        if ctx.snapshot.branch != self.ctx.snapshot.branch
            || ctx.snapshot.commit != self.ctx.snapshot.commit
            || ctx.principal != self.ctx.principal
            || ctx.namespace != self.ctx.namespace
            || ctx.policy_tags != self.ctx.policy_tags
            || self
                .ctx
                .snapshot
                .valid_at
                .is_some_and(|t| ctx.snapshot.valid_at != Some(t))
        {
            return Err(Error::PermissionDenied);
        }
        Ok(())
    }
    async fn allowed_evidence(
        &self,
        ctx: &AuthContext,
        rows: &[FactRecord],
    ) -> Result<RoaringBitmap> {
        self.check_context(ctx)?;
        if ctx.snapshot.valid_at.is_none() {
            return Err(Error::PermissionDenied);
        }
        let handles = rows.iter().map(|r| r.handle.clone()).collect::<Vec<_>>();
        let indices = self.security.filter_facts(ctx, &handles).await?;
        let mut temporal = Vec::new();
        let masks = if ctx.snapshot.valid_at == self.ctx.snapshot.valid_at {
            &self.masks
        } else {
            for s in &self.graph.segments {
                temporal.push(self.security.allowed_ordinals(ctx, s.id).await?);
            }
            &temporal
        };
        let mut result = RoaringBitmap::new();
        for i in indices {
            let r = rows.get(i as usize).ok_or(Error::PermissionDenied)?;
            if r.handle.tenant != ctx.snapshot.branch.tenant {
                return Err(Error::PermissionDenied);
            }
            if self.visible_with(r.subject, masks)? {
                if let Ok(Value::Node(peer)) = r.object.decode(None)
                    && !self.visible_with(peer, masks)?
                {
                    continue;
                }
                result.insert(i);
            }
        }
        Ok(result)
    }
}

// These methods require the same raw storage capability as `neighbors`. An
// authorization grant alone exposes neither degree, work count nor node lists.
impl SnapshotGraph {
    fn check_grants(&self, grants: &AuthorizedGraph) -> Result<()> {
        if !std::ptr::eq(self, grants.graph.as_ref()) {
            return Err(Error::PermissionDenied);
        }
        Ok(())
    }
    pub fn endpoint_visible(&self, grants: &AuthorizedGraph, node: NodeId) -> Result<bool> {
        self.check_grants(grants)?;
        grants.node_visible(node)
    }
    pub async fn allowed_evidence(
        &self,
        grants: &AuthorizedGraph,
        ctx: &AuthContext,
        rows: &[FactRecord],
    ) -> Result<RoaringBitmap> {
        self.check_grants(grants)?;
        grants.allowed_evidence(ctx, rows).await
    }
    pub async fn historical_evidence(
        &self,
        grants: &AuthorizedGraph,
        ctx: &AuthContext,
        rows: &[FactRecord],
    ) -> Result<HistoryGrants> {
        self.check_grants(grants)?;
        grants.check_context(ctx)?;
        if ctx.snapshot.valid_at.is_some() || grants.ctx.snapshot.valid_at.is_some() {
            return Err(Error::PermissionDenied);
        }
        let handles = rows.iter().map(|r| r.handle.clone()).collect::<Vec<_>>();
        let mut allowed = grants
            .security
            .historical_grants(ctx, &handles)
            .await?
            .into_rows(rows.len())?;
        let mut intervals_checked = 0usize;
        for (row, intervals) in rows.iter().zip(&mut allowed) {
            if row.handle.tenant != ctx.snapshot.branch.tenant {
                return Err(Error::PermissionDenied);
            }
            intervals_checked = intervals_checked.saturating_add(intervals.len());
            limit(intervals_checked, self.budget.max_edges)?;
            if intervals.is_empty() {
                continue;
            }
            let target_visible = match row.object.decode(None) {
                Ok(Value::Node(target)) => grants.node_visible(target)?,
                _ => true,
            };
            if !target_visible || !grants.node_visible(row.subject)? {
                intervals.clear();
            }
        }
        Ok(HistoryGrants::new(allowed))
    }
    /// Raw physical upper bound for storage-side costing.
    pub fn degree(&self, node: NodeId, direction: Direction) -> Result<usize> {
        let mut n = self.deltas(node, direction).len();
        for synopsis in &self.degrees {
            n = n.saturating_add(
                usize::try_from(synopsis.degree(node, direction).map_err(format_error)?)
                    .unwrap_or(usize::MAX),
            );
        }
        Ok(n)
    }
    /// Enumerate candidate subjects only for a probe with both endpoints unbound.
    /// Grants are checked again on both endpoints of every matching edge.
    pub fn subjects(
        &self,
        charge: &mut dyn FnMut(usize) -> Result<()>,
    ) -> Result<BTreeSet<NodeId>> {
        let mut nodes = BTreeSet::new();
        for segment in &self.segments {
            let reader = SegmentReader::open(segment).map_err(format_error)?;
            for ord in 0..segment.node_count {
                charge(1)?;
                nodes.insert(reader.node(LocalOrdinal(ord)).map_err(format_error)?);
                limit(nodes.len(), self.budget.max_nodes)?;
            }
        }
        for node in self.outgoing.keys() {
            charge(1)?;
            nodes.insert(*node);
            limit(nodes.len(), self.budget.max_nodes)?;
        }
        Ok(nodes)
    }
    /// Physical source slots for conflict governance. At a history view the
    /// caller must intersect governed intervals with exact historical evidence
    /// grants before publishing any row.
    pub async fn query_candidates(
        &self,
        grants: &AuthorizedGraph,
        node: NodeId,
        direction: Direction,
        charge: &mut (dyn FnMut(usize) -> Result<()> + Send),
    ) -> Result<Vec<FactRecord>> {
        self.check_grants(grants)?;
        let rows = self.read(node, direction, Some(&grants.masks), charge)?;
        if self.snapshot.valid_at.is_none() {
            return Ok(rows);
        }
        Self::filter(rows, &grants.ctx, grants.security.as_ref()).await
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
        for field in crate::search_fields_v2::fields(&old)? {
            fields.insert(field.scoped_key(), field);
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
    match storage
        .media_delta_v2(&view, state.segment_checkpoint)
        .await
    {
        Ok(media) => {
            for (node, alive) in media.nodes {
                nodes.insert(node, alive);
            }
            for field in media.fields {
                let key = field.scoped_key();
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
            view.clone(),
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
        // The v1 CSR slot has native replacement semantics. Independent members
        // retain their own version chains and participate through their overlay.
        match storage.rdf_members(&view, &[f.handle.id]).await {
            Ok(rows) if matches!(rows.as_slice(), [Some(_)]) => continue,
            Ok(rows) if matches!(rows.as_slice(), [None]) => {}
            Err(Error::Unsupported {
                operation: "RDF member lookup",
            }) => {}
            Err(e) => return Err(e),
            Ok(_) => return Err(invalid("RDF lookup", "unexpected cardinality")),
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
        let mut specs = BTreeMap::new();
        for f in &fields {
            if f.format == media_v2::FieldFormat::Text {
                continue;
            }
            let key = (f.fact.predicate, f.model_id, f.format.modality());
            if let std::collections::btree_map::Entry::Vacant(entry) = specs.entry(key) {
                let definition = match storage
                    .media_slot_definition(&view, key.0, key.1, key.2)
                    .await
                {
                    Ok(bytes) => bytes,
                    Err(Error::Unsupported {
                        operation: "extended media slot definition",
                    }) if FieldFormat::try_from(f.format).is_ok() => None,
                    Err(err) => return Err(err),
                };
                let spec = match definition {
                    Some(bytes) => crate::vector::v3::SlotSpec::from_definition(&bytes),
                    None => crate::vector::v3::SlotSpec::new(key.0, key.1, f.format, None),
                }
                .map_err(format_error)?;
                entry.insert(spec);
            }
        }
        let segment = crate::search_fields_v2::seal(segment, &fields, &specs)?;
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
