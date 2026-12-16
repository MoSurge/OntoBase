use super::*;
use std::collections::{BTreeMap, BTreeSet};

type Posting<K> = std::collections::HashMap<(PredId, K), Vec<usize>>;
#[derive(Default)]
struct Adjacency {
    out: Posting<NodeId>,
    incoming: Posting<EncodedValue>,
    all: Posting<()>,
}
impl Adjacency {
    fn new(rows: &[FactRecord], graph: bool) -> Self {
        let mut index = Self::default();
        for (i, row) in rows.iter().enumerate() {
            if graph && peer(row.object).is_none() {
                continue;
            }
            index
                .out
                .entry((row.predicate, row.subject))
                .or_default()
                .push(i);
            index
                .incoming
                .entry((row.predicate, row.object))
                .or_default()
                .push(i);
            index.all.entry((row.predicate, ())).or_default().push(i);
        }
        index
    }
    fn posting(&self, p: Probe) -> &[usize] {
        let indices = if let Some(s) = p.subject {
            self.out.get(&(p.predicate, s))
        } else if let Some(o) = p.object {
            self.incoming.get(&(p.predicate, o))
        } else {
            self.all.get(&(p.predicate, ()))
        };
        indices.map_or(&[], Vec::as_slice)
    }
}

pub(super) struct Domain {
    physical: Adjacency,
    logical: Adjacency,
    rows: RdfQueryRows,
    sources: BTreeMap<FactId, Vec<ValidInterval>>,
    nodes: BTreeSet<NodeId>,
    ctx: AuthContext,
}

pub(super) enum ReadGraph {
    Global(GraphRelation),
    Domain(Box<Domain>),
}

fn peer(o: EncodedValue) -> Option<NodeId> {
    NodeId::from_be_bytes(o.as_bytes().try_into().ok()?).ok()
}

impl Domain {
    pub(super) fn new(
        mut rows: RdfQueryRows,
        ctx: AuthContext,
        budget: GraphBudget,
        left: &mut ReasoningBudget,
    ) -> Result<Self> {
        let started = std::time::Instant::now();
        let visits = rows
            .stated
            .len()
            .saturating_mul(2)
            .saturating_add(rows.closure.len());
        let bytes = visits.saturating_mul(192);
        for (n, limit, resource) in [
            (visits, left.max_candidates, "authorized graph index visits"),
            (bytes, left.max_bytes, "authorized graph index bytes"),
            (
                rows.stated.len(),
                budget.max_edges,
                "authorized graph edges",
            ),
        ] {
            if n > limit {
                return Err(Error::ReasoningBudget {
                    epoch: ctx.snapshot.commit,
                    rule: None,
                    stratum: None,
                    resource,
                    limit,
                    used: limit.saturating_add(1),
                });
            }
        }
        left.max_candidates -= visits;
        left.max_bytes -= bytes;
        let mut nodes = BTreeSet::new();
        let mut sources = BTreeMap::<_, Vec<_>>::new();
        for row in &rows.stated {
            sources.entry(row.handle.id).or_default().push(row.valid);
        }
        for row in rows.closure.iter().chain(&rows.stated) {
            nodes.insert(row.subject);
            nodes.extend(peer(row.object));
        }
        if nodes.len() > budget.max_nodes {
            return Err(Error::ReasoningBudget {
                epoch: ctx.snapshot.commit,
                rule: None,
                stratum: None,
                resource: "authorized graph nodes",
                limit: budget.max_nodes,
                used: budget.max_nodes.saturating_add(1),
            });
        }
        for spans in sources.values_mut() {
            *spans = ValidInterval::union(std::mem::take(spans));
        }
        left.timeout = left
            .timeout
            .checked_sub(started.elapsed())
            .ok_or(Error::Timeout {
                operation: "index authorized graph",
                timeout: left.timeout,
            })?;
        // The native graph consumes visible statements and conclusions only.
        // Detailed proofs remain available via the immutable pinned proof bag.
        rows = RdfQueryRows {
            stated: rows.stated,
            closure: rows.closure,
            ..Default::default()
        };
        Ok(Self {
            physical: Adjacency::new(&rows.stated, true),
            logical: Adjacency::new(&rows.closure, false),
            rows,
            sources,
            nodes,
            ctx,
        })
    }
    fn grants(&self, ctx: &AuthContext, rows: &[FactRecord]) -> Result<Vec<Vec<ValidInterval>>> {
        if ctx.principal != self.ctx.principal
            || ctx.namespace != self.ctx.namespace
            || ctx.policy_tags != self.ctx.policy_tags
            || ctx.snapshot.branch != self.ctx.snapshot.branch
            || ctx.snapshot.commit != self.ctx.snapshot.commit
            || self
                .ctx
                .snapshot
                .valid_at
                .is_some_and(|at| ctx.snapshot.valid_at != Some(at))
        {
            return Err(Error::PermissionDenied);
        }
        Ok(rows
            .iter()
            .map(|row| {
                self.sources
                    .get(&row.handle.id)
                    .map_or_else(Vec::new, |grants| {
                        ValidInterval::intersect_unions(&[row.valid], grants)
                    })
            })
            .collect())
    }
    fn index(&self, r: QueryRelation) -> &Adjacency {
        match r {
            QueryRelation::Graph => &self.physical,
            QueryRelation::Ontology => &self.logical,
        }
    }
    pub(super) fn graph_posting(&self, probe: Probe) -> &[usize] {
        self.physical.posting(probe)
    }
    pub(super) fn empty_cost(&self, r: QueryRelation, p: Probe) -> Option<usize> {
        self.index(r).posting(p).is_empty().then_some(match r {
            QueryRelation::Graph => self.rows.stated.len(),
            QueryRelation::Ontology => self.rows.closure.len(),
        })
    }
    pub(super) fn scan(
        &self,
        relation: QueryRelation,
        p: Probe,
        limits: &JoinContext,
    ) -> Result<RowStream> {
        let rows = match relation {
            QueryRelation::Graph => &self.rows.stated,
            QueryRelation::Ontology => &self.rows.closure,
        };
        let mut held = limits.reserve(0)?;
        let mut result = Vec::new();
        let posting = self.index(relation).posting(p);
        let mut next = 0;
        for &i in posting {
            limits.visit(i + 1 - next)?;
            next = i + 1;
            let row = &rows[i];
            if p.predicate == row.predicate
                && p.subject.is_none_or(|s| s == row.subject)
                && p.object.is_none_or(|o| o == row.object)
                && (!matches!(relation, QueryRelation::Graph) || peer(row.object).is_some())
            {
                held.grow(2 * size_of::<FactRecord>())?;
                result.push(row.clone());
            }
        }
        if next < rows.len() {
            limits.visit(rows.len() - next)?;
        }
        result.sort_by_key(|r| (r.subject, r.object, r.valid.start(), r.handle.id));
        Ok(Box::pin(stream::iter(result).map(move |r| {
            let _hold = &held;
            Ok(r)
        })))
    }
    pub(super) fn stated(&self) -> &[FactRecord] {
        &self.rows.stated
    }
}

impl ReadGraph {
    pub(super) fn endpoints_visible(&self, row: &FactRecord) -> Result<bool> {
        self.visible_endpoints(ReasoningTriple {
            subject: row.subject,
            predicate: row.predicate,
            object: row.object,
        })
    }
}

#[async_trait]
impl QueryEvidence for ReadGraph {
    fn visible_endpoints(&self, key: ReasoningTriple) -> Result<bool> {
        match self {
            Self::Global(g) => g.visible_endpoints(key),
            Self::Domain(d) => Ok(d.nodes.contains(&key.subject)
                && peer(key.object).is_none_or(|n| d.nodes.contains(&n))),
        }
    }
    async fn allowed(&self, ctx: &AuthContext, rows: &[FactRecord]) -> Result<RoaringBitmap> {
        match self {
            Self::Global(g) => g.allowed(ctx, rows).await,
            Self::Domain(d) => {
                let t = ctx.snapshot.valid_at.ok_or(Error::PermissionDenied)?;
                Ok(d.grants(ctx, rows)?
                    .iter()
                    .enumerate()
                    .filter(|(_, vs)| vs.iter().any(|v| v.contains(t)))
                    .filter_map(|(i, _)| u32::try_from(i).ok())
                    .collect())
            }
        }
    }
    async fn historical_grants(
        &self,
        ctx: &AuthContext,
        rows: &[FactRecord],
    ) -> Result<HistoryGrants> {
        match self {
            Self::Global(g) => g.historical_grants(ctx, rows).await,
            Self::Domain(d) => Ok(HistoryGrants::new(d.grants(ctx, rows)?)),
        }
    }
}
