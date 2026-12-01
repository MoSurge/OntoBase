//! Physical graph relation pinned to one OSEG set, hot overlay and caller.
use crate::join::{JoinContext, Probe, ProbeDirection, Relation, RowStream};
use futures_util::{StreamExt, stream};
use ontobase_segment::{
    Direction,
    graph::{AuthorizedGraph, GraphBudget, SnapshotGraph},
};
use ontobase_traits::*;
use std::sync::Arc;

pub(crate) struct GraphRelation {
    graph: Arc<SnapshotGraph>,
    grants: AuthorizedGraph,
}

#[async_trait]
impl QueryEvidence for GraphRelation {
    fn visible_endpoints(&self, triple: ReasoningTriple) -> Result<bool> {
        self.visible(triple.subject, triple.object)
    }
    async fn allowed(&self, ctx: &AuthContext, rows: &[FactRecord]) -> Result<RoaringBitmap> {
        self.graph.allowed_evidence(&self.grants, ctx, rows).await
    }
    async fn historical_grants(
        &self,
        ctx: &AuthContext,
        rows: &[FactRecord],
    ) -> Result<HistoryGrants> {
        self.graph
            .historical_evidence(&self.grants, ctx, rows)
            .await
    }
}

fn endpoint(probe: Probe) -> (Direction, Option<NodeId>) {
    match probe.direction {
        ProbeDirection::Outgoing => (Direction::Out, probe.subject),
        ProbeDirection::Incoming => (Direction::In, probe.object.and_then(node)),
    }
}
fn node(value: EncodedValue) -> Option<NodeId> {
    NodeId::from_be_bytes(value.as_bytes().try_into().ok()?).ok()
}

impl GraphRelation {
    pub(crate) fn endpoints_visible(&self, row: &FactRecord) -> Result<bool> {
        self.visible(row.subject, row.object)
    }
    fn visible(&self, subject: NodeId, object: EncodedValue) -> Result<bool> {
        if let Some(target) = node(object)
            && !self.graph.endpoint_visible(&self.grants, target)?
        {
            return Ok(false);
        }
        self.graph.endpoint_visible(&self.grants, subject)
    }
    pub(crate) async fn open(
        storage: &dyn StorageBackend,
        manifest: &SemanticSnapshot,
        ctx: AuthContext,
        security: Arc<dyn SecurityEvaluator>,
        budget: GraphBudget,
    ) -> Result<Self> {
        if manifest.commit != ctx.snapshot.commit || manifest.branch != ctx.snapshot.branch {
            return Err(Error::PermissionDenied);
        }
        let graph = Arc::new(
            SnapshotGraph::open_manifest(storage, manifest, ctx.snapshot.clone(), budget).await?,
        );
        let grants = graph.authorize(ctx, security).await?;
        Ok(Self { graph, grants })
    }
}

#[async_trait]
impl Relation for GraphRelation {
    fn estimate(&self, probe: Probe) -> Option<usize> {
        let (direction, focus) = endpoint(probe);
        self.graph.degree(focus?, direction).ok()
    }
    async fn scan(&self, probe: Probe, limits: &JoinContext) -> Result<RowStream> {
        limits.check()?;
        if probe.object.is_some_and(|o| node(o).is_none()) {
            return Ok(Box::pin(stream::empty()));
        }
        let (direction, focus) = endpoint(probe);
        let mut retained = limits.reserve(0)?;
        let scan_node = |node, direction| async move {
            let mut scratch = limits.reserve(0)?;
            let mut charge = |n: usize| {
                limits.visit(n)?;
                // Per candidate: the physical row, merge key, node-state entry,
                // security handle and tree/allocator overhead.
                scratch.grow(n.saturating_mul(2 * size_of::<FactRecord>() + 192))
            };
            let mut rows = self
                .graph
                .query_candidates(&self.grants, node, direction, &mut charge)
                .await?;
            rows.retain(|r| {
                r.handle.kind == FactKind::Stated
                    && r.predicate == probe.predicate
                    && probe.subject.is_none_or(|s| s == r.subject)
                    && probe.object.is_none_or(|o| o == r.object)
            });
            Ok::<_, Error>(rows)
        };
        let mut rows = if let Some(focus) = focus {
            scan_node(focus, direction).await?
        } else {
            let mut enumeration = limits.reserve(0)?;
            let nodes = self.graph.subjects(&mut |n| {
                limits.visit(n)?;
                enumeration.grow(n.saturating_mul(64))
            })?;
            let mut all = Vec::new();
            for subject in nodes {
                let part = scan_node(subject, Direction::Out).await?;
                retained.grow(part.len().saturating_mul(2 * size_of::<FactRecord>()))?;
                all.extend(part);
            }
            all
        };
        if focus.is_some() {
            retained.grow(rows.capacity().saturating_mul(size_of::<FactRecord>()))?;
        }
        // Stable prefix grouping supports multiway probes in either direction.
        rows.sort_unstable_by_key(|r| (r.subject, r.object, r.valid.start(), r.handle.id));
        Ok(Box::pin(stream::iter(rows).map(move |row| {
            let _keep_alive = &retained;
            Ok(row)
        })))
    }
}
