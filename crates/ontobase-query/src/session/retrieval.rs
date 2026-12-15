use super::*;
use crate::join::{JoinReservation, ProbeDirection};
use crate::retrieval::{Edge, Node, RetrievalGraph, RetrievalRequest, invalid, limit};
use datafusion_execution::memory_pool::MemoryPool;
use ontobase_id::Value;
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

#[cfg(test)]
mod tests;

fn number(n: NodeId) -> u64 {
    u64::from_be_bytes(n.to_be_bytes())
}
fn triple(key: ReasoningTriple) -> Json {
    json!([
        number(key.subject),
        key.predicate.get(),
        key.object.as_bytes()
    ])
}
fn leaf(row: &FactRecord) -> Json {
    // An L1 rewrite retains the source FactId but changes the returned triple.
    // Name the original assertion by its immutable ID in either case.
    json!({"stated": u64::from_be_bytes(row.handle.id.to_be_bytes()), "trust": row.handle.trust as u8})
}

/// Serialize only the authorized instant. A granted instant does not certify
/// the full physical interval of any of the proof's leaves.
fn tree(
    root: &ProofNode,
    at: TimestampNs,
    depth: usize,
    limits: &JoinContext,
    scratch: &mut JoinReservation,
) -> Result<(Json, TrustTier)> {
    limits.visit(1)?;
    scratch.grow(1536usize.saturating_add(root.rule.len().saturating_mul(8)))?;
    if depth > 128 || !root.valid.contains(at) {
        return Err(Error::PermissionDenied);
    }
    let mut trust = TrustTier::SystemVerified;
    let mut premises = Vec::new();
    for item in &root.premises {
        limits.visit(1)?;
        let (value, tier) = match item {
            Evidence::Stated(row) if row.valid.contains(at) => {
                scratch.grow(768)?;
                (leaf(row), row.handle.trust)
            }
            Evidence::Inferred(p) => tree(p, at, depth + 1, limits, scratch)?,
            _ => return Err(Error::PermissionDenied),
        };
        trust = trust.combine(tier);
        premises.push(value);
    }
    Ok((
        json!({"rule":root.rule.as_ref(), "conclusion":triple(root.conclusion), "premises":premises}),
        trust,
    ))
}

impl QuerySession {
    async fn retrieval_witness(
        &self,
        row: &FactRecord,
        at: TimestampNs,
        limits: &JoinContext,
        scratch: &mut JoinReservation,
    ) -> Result<Option<(Json, TrustTier)>> {
        if !row.valid.contains(at) {
            return Err(Error::PermissionDenied);
        }
        if row.handle.kind == FactKind::Stated {
            return Ok(Some((leaf(row), row.handle.trust)));
        }
        let (proof, visits) = self
            .reader
            .view
            .retrieval_proof(
                self.context(),
                row.handle.id,
                &*self.reader.graph,
                self.reader.budget(limits),
            )
            .await?;
        limits.visit(visits)?;
        proof
            .map(|p| {
                let (witness, tier) = tree(&p, at, 0, limits, scratch)?;
                Ok((witness, tier.combine(row.handle.trust)))
            })
            .transpose()
    }
    /// Build the canonical authorized graph at one business instant.
    pub async fn retrieve(&self, request: &RetrievalRequest) -> Result<RetrievalGraph> {
        self.check_cached()?;
        let at =
            self.context().snapshot.valid_at.ok_or_else(|| {
                invalid("valid_at", "retrieval requires a common business instant")
            })?;
        let budget = self.reader.budget;
        let options = JoinOptions {
            max_visits: budget.max_candidates,
            max_bytes: budget.max_bytes,
            timeout: budget.timeout,
            ..Default::default()
        };
        let pool: Arc<dyn MemoryPool> = Arc::new(FairSpillPool::new(options.max_bytes));
        let limits = JoinContext::new(options, &pool).map_err(|source| Error::Backend {
            operation: "retrieval memory pool",
            source: Box::new(source),
        })?;
        let walk = Walk::new(self, request, at, &limits)?;
        let graph = tokio::time::timeout(limits.remaining_time(), walk.run(pool))
            .await
            .map_err(|_| Error::Timeout {
                operation: "retrieve authorized graph",
                timeout: budget.timeout,
            })??;
        self.check_cached()?;
        Ok(graph)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Edge,
    Passage,
    SeedEvidence,
}

#[derive(Default)]
struct NodeRecords {
    passages: BTreeSet<String>,
    anchors: BTreeSet<String>,
}

/// Negative prefilter on *visible* endpoints. Adjacent bits are forward
/// and reverse presence. Predicates colliding modulo 32 only cost an extra
/// lookup in the exact index; neither masks nor hash iteration rank nodes.
struct Presence {
    masks: HashMap<NodeId, u64>,
    empty_cost: usize,
    _scratch: JoinReservation,
}
impl Presence {
    fn bit(predicate: PredId) -> u64 {
        1 << (2 * (predicate.get() % 32))
    }

    fn new(
        graph: &ReadGraph,
        request: &RetrievalRequest,
        limits: &JoinContext,
    ) -> Result<Option<Self>> {
        let ReadGraph::Domain(domain) = graph else {
            return Ok(None);
        };
        if request.edge_predicates.len() < 4
            || !request.ontology_predicates.is_empty()
            || !request.passage_predicates.is_empty()
            || !request.seed_evidence_predicates.is_empty()
            || request.seeds.is_empty()
        {
            return Ok(None);
        }
        let rows = domain.stated();
        // Never displace the original walk. For a pure Stated-edge request,
        // each row adds at most two endpoint reservations (2 * 384), one
        // edge (288 + 2 * <=128 decimal JSON bytes), and two scan buffers.
        // One 1024-byte witness scratch is live at any time. Seeds already
        // have their own reservation. Skip the hint unless *all* would fit.
        let bytes = rows.len().saturating_mul(128);
        let required = rows
            .len()
            .saturating_mul(2048 + 2 * size_of::<FactRecord>())
            .saturating_add(1024)
            .saturating_add(bytes);
        if required > limits.remaining_bytes() || rows.len() > limits.remaining_visits() {
            return Ok(None);
        }
        let Ok(scratch) = limits.reserve(bytes) else {
            return Ok(None);
        };
        let mut masks = HashMap::with_capacity(rows.len().saturating_mul(2));
        for (i, row) in rows.iter().enumerate() {
            if i % 256 == 0 {
                limits.check()?;
            }
            if row.handle.kind != FactKind::Stated {
                return Ok(None);
            }
            if let Ok(o) = <[u8; 8]>::try_from(row.object.as_bytes())
                && let Ok(peer) = NodeId::from_be_bytes(o)
            {
                let bit = Self::bit(row.predicate);
                *masks.entry(row.subject).or_insert(0) |= bit;
                *masks.entry(peer).or_insert(0) |= bit << 1;
            }
        }
        Ok(Some(Self {
            masks,
            empty_cost: rows.len().saturating_add(1),
            _scratch: scratch,
        }))
    }
}

struct Walk<'a> {
    session: &'a QuerySession,
    request: &'a RetrievalRequest,
    at: TimestampNs,
    limits: &'a JoinContext,
    held: JoinReservation,
    weights: BTreeMap<NodeId, f64>,
    seen: BTreeSet<NodeId>,
    queue: VecDeque<(NodeId, usize)>,
    nodes: BTreeMap<NodeId, NodeRecords>,
    // Alternate supports certify one transition, irrespective of proof count.
    edges: BTreeMap<(NodeId, PredId, NodeId), String>,
    trust: TrustTier,
}
impl<'a> Walk<'a> {
    fn new(
        session: &'a QuerySession,
        request: &'a RetrievalRequest,
        at: TimestampNs,
        limits: &'a JoinContext,
    ) -> Result<Self> {
        let mut held = limits.reserve(0)?;
        let mut weights = BTreeMap::<NodeId, f64>::new();
        for &(id, weight) in &request.seeds {
            limits.visit(1)?;
            if !weight.is_finite() || weight < 0.0 {
                return Err(invalid(
                    "retrieval seed",
                    "expected a finite nonnegative weight",
                ));
            }
            if weight == 0.0 {
                continue;
            }
            if !weights.contains_key(&id) {
                held.grow(192)?;
            }
            let entry = weights.entry(id).or_default();
            *entry += weight;
            if !entry.is_finite() {
                return Err(invalid("retrieval seed", "weight overflow"));
            }
            limit(
                session.context().snapshot.commit,
                "retrieval seeds",
                weights.len(),
                request.max_nodes,
            )?;
        }
        Ok(Self {
            session,
            request,
            at,
            limits,
            held,
            seen: weights.keys().copied().collect(),
            queue: weights.keys().map(|&id| (id, 0)).collect(),
            weights,
            nodes: BTreeMap::new(),
            edges: BTreeMap::new(),
            trust: TrustTier::SystemVerified,
        })
    }
    async fn run(mut self, pool: Arc<dyn MemoryPool>) -> Result<RetrievalGraph> {
        let physical = SessionRelation {
            read: self.session.reader.clone(),
            relation: QueryRelation::Graph,
        };
        let logical = SessionRelation {
            read: self.session.reader.clone(),
            relation: QueryRelation::Ontology,
        };
        let r = self.request;
        let presence = if self.queue.is_empty() {
            None
        } else {
            Presence::new(&physical.read.graph, r, self.limits)?
        };
        while let Some((focus, depth)) = self.queue.pop_front() {
            self.limits.visit(1)?;
            let (mask, debit) = presence.as_ref().map_or((u64::MAX, 0), |p| {
                (
                    p.masks.get(&focus).copied().unwrap_or_default(),
                    p.empty_cost,
                )
            });
            for (source, predicates, role) in [
                (&physical, &r.edge_predicates, Role::Edge),
                (&logical, &r.ontology_predicates, Role::Edge),
                (&logical, &r.passage_predicates, Role::Passage),
                (&logical, &r.seed_evidence_predicates, Role::SeedEvidence),
            ] {
                if role == Role::SeedEvidence && !self.weights.contains_key(&focus) {
                    continue;
                }
                let mut unused = 0usize;
                for &predicate in predicates {
                    let bit = Presence::bit(predicate);
                    if mask & bit == 0 {
                        unused = unused.saturating_add(debit);
                    } else {
                        let outgoing = Probe {
                            subject: Some(focus),
                            object: None,
                            predicate,
                            direction: ProbeDirection::Outgoing,
                        };
                        self.probe_or_skip(source, outgoing, role, depth, &mut unused)
                            .await?;
                    }
                    if role == Role::Edge {
                        if mask & (bit << 1) == 0 {
                            unused = unused.saturating_add(debit);
                            continue;
                        }
                        let incoming = Probe {
                            subject: None,
                            object: Some(EncodedValue::node(focus)),
                            predicate,
                            direction: ProbeDirection::Incoming,
                        };
                        self.probe_or_skip(source, incoming, role, depth, &mut unused)
                            .await?;
                    }
                }
                if unused > 0 {
                    self.limits.visit(unused)?;
                }
            }
        }
        drop(presence);
        self.limits.check()?;
        self.finish(pool)
    }
    async fn probe_or_skip(
        &mut self,
        source: &SessionRelation,
        probe: Probe,
        role: Role,
        depth: usize,
        unused: &mut usize,
    ) -> Result<()> {
        if let ReadGraph::Domain(d) = &*source.read.graph {
            if role == Role::Edge && matches!(source.relation, QueryRelation::Graph) {
                // One-sided probes into the visible, node-only Stated graph.
                // Borrow singleton rows in place. Nontrivial postings still go
                // through the canonical sort and stream to keep the visit order.
                let rows = d.stated();
                match d.graph_posting(probe) {
                    [] => {
                        *unused = unused.saturating_add(1).saturating_add(rows.len());
                        return Ok(());
                    }
                    &[i] if rows[i].handle.kind == FactKind::Stated => {
                        let visits = std::mem::take(unused);
                        self.limits.visit(visits.saturating_add(2 + i))?;
                        let _buffer = self.limits.reserve(2 * size_of::<FactRecord>())?;
                        self.limits.visit(rows.len() - i)?;
                        self.stated_edge(&rows[i], depth)?;
                        return Ok(());
                    }
                    _ => {}
                }
            } else if let Some(n) = d.empty_cost(source.relation, probe) {
                *unused = unused.saturating_add(1).saturating_add(n);
                return Ok(());
            }
        }
        if *unused > 0 {
            self.limits.visit(std::mem::take(unused))?;
        }
        self.probe(source, probe, role, depth).await
    }
    fn stated_edge(&mut self, row: &FactRecord, depth: usize) -> Result<()> {
        let Value::Node(peer) = row
            .object
            .decode(None)
            .map_err(|_| invalid("retrieval value", "invalid object"))?
        else {
            return Ok(());
        };
        let _scratch = self.limits.reserve(1024)?;
        if !row.valid.contains(self.at) {
            return Err(Error::PermissionDenied);
        }
        self.trust = self.trust.combine(row.handle.trust);
        // The complete record contains only integers. Preserve the canonical
        // order and decimal encodings of the ordinary JSON witness.
        let line = format!(
            "{{\"edge\":[{},{},{}],\"proof\":{{\"stated\":{},\"trust\":{}}}}}\n",
            number(row.subject),
            row.predicate.get(),
            number(peer),
            u64::from_be_bytes(row.handle.id.to_be_bytes()),
            row.handle.trust as u8
        );
        self.edge(row, peer, line, depth)?;
        self.limit_nodes()
    }
    fn limit_nodes(&self) -> Result<()> {
        limit(
            self.session.context().snapshot.commit,
            "retrieval nodes",
            self.nodes.len(),
            self.request.max_nodes,
        )
    }
    async fn probe(
        &mut self,
        source: &SessionRelation,
        probe: Probe,
        role: Role,
        depth: usize,
    ) -> Result<()> {
        self.limits.visit(1)?;
        let mut rows = source.scan(probe, self.limits).await?;
        while let Some(row) = rows.try_next().await? {
            self.limits.visit(1)?;
            if role == Role::Edge && row.handle.kind == FactKind::Stated {
                self.stated_edge(&row, depth)?;
                continue;
            }
            let value = row
                .object
                .decode(None)
                .map_err(|_| invalid("retrieval value", "invalid object"))?;
            match (role, value) {
                (Role::Edge, Value::Node(_))
                | (Role::Passage, Value::ShortStr(_) | Value::DictRef(_))
                | (Role::SeedEvidence, _) => (),
                _ => continue,
            }
            let mut scratch = self.limits.reserve(1024)?;
            let Some((proof, trust)) = self
                .session
                .retrieval_witness(&row, self.at, self.limits, &mut scratch)
                .await?
            else {
                continue;
            };
            self.trust = self.trust.combine(trust);
            match (role, value) {
                (Role::Edge, Value::Node(peer)) => {
                    let line = json!({"edge":[number(row.subject),row.predicate.get(),number(peer)],"proof":proof})
                        .to_string()
                        + "\n";
                    self.edge(&row, peer, line, depth)?;
                }
                (Role::Passage, Value::ShortStr(text)) => {
                    self.passage(&row, text, proof, &mut scratch)?
                }
                (Role::Passage, Value::DictRef(id)) => {
                    let text = self
                        .session
                        .reader
                        .storage
                        .resolve_text(&self.session.manifest.branch, id)
                        .await?;
                    self.passage(&row, &text, proof, &mut scratch)?;
                }
                (Role::SeedEvidence, _) => {
                    let evidence=json!({"triple":triple(ReasoningTriple{subject:row.subject,predicate:row.predicate,object:row.object}), "proof":proof}).to_string();
                    self.record(row.subject, evidence, Role::SeedEvidence)?;
                }
                _ => return Err(invalid("retrieval row", "incompatible predicate value")),
            }
            self.limit_nodes()?;
        }
        Ok(())
    }
    fn passage(
        &mut self,
        row: &FactRecord,
        text: &str,
        proof: Json,
        scratch: &mut JoinReservation,
    ) -> Result<()> {
        scratch.grow(text.len().saturating_mul(8))?;
        let body =
            json!({"passage":text,"predicate":row.predicate.get(),"proof":proof}).to_string();
        self.record(row.subject, body, Role::Passage)
    }
    fn record(&mut self, node: NodeId, line: String, role: Role) -> Result<()> {
        let docs = self.nodes.entry(node).or_default();
        let records = match role {
            Role::SeedEvidence => &mut docs.anchors,
            Role::Passage => &mut docs.passages,
            Role::Edge => return Err(invalid("retrieval document", "expected a node record")),
        };
        if !records.contains(&line) {
            self.held
                .grow(384usize.saturating_add(line.len().saturating_mul(3)))?;
            records.insert(line);
        }
        Ok(())
    }
    fn edge(&mut self, row: &FactRecord, peer: NodeId, line: String, depth: usize) -> Result<()> {
        use std::collections::btree_map::Entry;
        let key = (row.subject, row.predicate, peer);
        match self.edges.entry(key) {
            Entry::Vacant(e) => {
                self.held
                    .grow(288usize.saturating_add(line.len().saturating_mul(2)))?;
                e.insert(line);
            }
            Entry::Occupied(mut e) => {
                if (line.len(), &line) < (e.get().len(), e.get()) {
                    e.insert(line);
                }
            }
        }
        let epoch = self.session.context().snapshot.commit;
        limit(
            epoch,
            "retrieval edges",
            self.edges.len(),
            self.request.max_edges,
        )?;
        for endpoint in [row.subject, peer] {
            if let Entry::Vacant(e) = self.nodes.entry(endpoint) {
                self.held.grow(256)?;
                e.insert(NodeRecords::default());
            }
            if self.seen.insert(endpoint) {
                limit(
                    epoch,
                    "retrieval depth",
                    depth + 1,
                    self.session.reader.budget.max_depth,
                )?;
                self.held.grow(128)?;
                self.queue.push_back((endpoint, depth + 1));
            }
        }
        Ok(())
    }
    fn finish(mut self, pool: Arc<dyn MemoryPool>) -> Result<RetrievalGraph> {
        let mut ids = BTreeMap::new();
        let mut nodes = Vec::with_capacity(self.nodes.len());
        for (id, docs) in self.nodes {
            self.limits.check()?;
            ids.insert(id, nodes.len());
            if docs.passages.is_empty() && docs.anchors.is_empty() {
                nodes.push(Node {
                    id,
                    line: format!(
                        "{{\"node\":{},\"passages\":[],\"seed_evidence\":[]}}\n",
                        number(id)
                    ),
                });
                continue;
            }
            let texts = docs.passages.into_iter().collect::<Vec<_>>().join(",");
            let anchors = docs.anchors.into_iter().collect::<Vec<_>>().join(",");
            nodes.push(Node {
                id,
                line: format!(
                    "{{\"node\":{},\"passages\":[{}],\"seed_evidence\":[{}]}}\n",
                    number(id),
                    texts,
                    anchors
                ),
            });
        }
        let mut adjacency = vec![vec![]; nodes.len()];
        let mut edges = Vec::with_capacity(self.edges.len());
        for ((s, predicate, o), line) in self.edges {
            let (a, b) = (ids[&s], ids[&o]);
            adjacency[a].push((b, edges.len()));
            if a != b {
                adjacency[b].push((a, edges.len()));
            }
            edges.push(Edge {
                ends: [a, b],
                predicate,
                line,
            });
        }
        self.weights.retain(|id, _| ids.contains_key(id));
        Ok(RetrievalGraph {
            ctx: self.session.context().clone(),
            nodes,
            edges,
            adjacency,
            seeds: self.weights,
            budget: self.session.reader.budget,
            trust: self.trust,
            identity: Arc::new(()),
            pool,
            _resident: self.held,
        })
    }
}
