use super::*;
use crate::join::{JoinReservation, ProbeDirection};
use crate::retrieval::{Edge, Node, RetrievalGraph, RetrievalRequest, invalid, limit};
use datafusion_execution::memory_pool::MemoryPool;
use ontobase_id::Value;
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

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
        tokio::time::timeout(limits.remaining_time(), walk.run(pool))
            .await
            .map_err(|_| Error::Timeout {
                operation: "retrieve authorized graph",
                timeout: budget.timeout,
            })?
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
        while let Some((focus, depth)) = self.queue.pop_front() {
            self.limits.visit(1)?;
            for (source, predicates, role) in [
                (&physical, &r.edge_predicates, Role::Edge),
                (&logical, &r.ontology_predicates, Role::Edge),
                (&logical, &r.passage_predicates, Role::Passage),
                (&logical, &r.seed_evidence_predicates, Role::SeedEvidence),
            ] {
                if role == Role::SeedEvidence && !self.weights.contains_key(&focus) {
                    continue;
                }
                for &predicate in predicates {
                    let outgoing = Probe {
                        subject: Some(focus),
                        object: None,
                        predicate,
                        direction: ProbeDirection::Outgoing,
                    };
                    self.probe(source, outgoing, role, depth).await?;
                    if role == Role::Edge {
                        let incoming = Probe {
                            subject: None,
                            object: Some(EncodedValue::node(focus)),
                            predicate,
                            direction: ProbeDirection::Incoming,
                        };
                        self.probe(source, incoming, role, depth).await?;
                    }
                }
            }
        }
        self.limits.check()?;
        self.finish(pool)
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
                (Role::Edge, Value::Node(peer)) => self.edge(&row, peer, proof, depth)?,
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
            limit(
                self.session.context().snapshot.commit,
                "retrieval nodes",
                self.nodes.len(),
                self.request.max_nodes,
            )?;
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
    fn edge(&mut self, row: &FactRecord, peer: NodeId, proof: Json, depth: usize) -> Result<()> {
        use std::collections::btree_map::Entry;
        let key = (row.subject, row.predicate, peer);
        let line = json!({"edge":[number(key.0),key.1.get(),number(key.2)],"proof":proof})
            .to_string()
            + "\n";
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
        for ((s, _, o), line) in self.edges {
            let (a, b) = (ids[&s], ids[&o]);
            adjacency[a].push((b, edges.len()));
            if a != b {
                adjacency[b].push((a, edges.len()));
            }
            edges.push(Edge { ends: [a, b], line });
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
