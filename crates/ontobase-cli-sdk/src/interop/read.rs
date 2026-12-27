use super::*;
use crate::language::{
    Witness,
    sparql::{self as language, Visible},
};
use crate::rdf::profile::{Assertion, encode};
use ontobase_id::Value;
use ontobase_query::{CacheMode, CacheTicket, QueryEngine};
use ontobase_runtime::OntoBase;
use std::{collections::BTreeSet, time::Instant};

fn witness(id: FactId) -> Witness {
    Witness {
        fact_id: format!("{:016x}", u64::from_be_bytes(id.to_be_bytes())),
        kind: "stated",
    }
}
fn new_id(id: FactId, valid: ValidInterval, variant: usize) -> Term {
    Term::Blank(format!(
        "a{:016x}_{:016x}_{variant}",
        u64::from_be_bytes(id.to_be_bytes()),
        valid.start().0 as u64
    ))
}
struct Names {
    named: BTreeMap<NodeId, Vec<(Term, ValidInterval)>>,
    stored: BTreeMap<FactId, Stored>,
    physical: BTreeMap<FactId, ReasoningTriple>,
}
type Sources = BTreeMap<FactId, Vec<(ValidInterval, Term)>>;
impl Names {
    fn new(rows: &ontobase_query::RdfQueryRows) -> Result<Self> {
        let mut names = Self {
            stored: BTreeMap::new(),
            named: BTreeMap::new(),
            physical: BTreeMap::new(),
        };
        for (id, raw) in &rows.terms {
            names.stored.insert(*id, Stored::load(raw)?);
        }
        for f in &rows.stated {
            names.physical.insert(
                f.handle.id,
                ReasoningTriple {
                    subject: f.subject,
                    predicate: f.predicate,
                    object: f.object,
                },
            );
            if let Some(stored) = names.stored.get(&f.handle.id) {
                names
                    .named
                    .entry(f.subject)
                    .or_default()
                    .push((stored.triple.subject.clone(), f.valid));
                if let Ok(Value::Node(obj)) = f.object.decode(None) {
                    names
                        .named
                        .entry(obj)
                        .or_default()
                        .push((stored.triple.object.clone(), f.valid));
                }
            }
        }
        for entries in names.named.values_mut() {
            let mut by_term = BTreeMap::<Term, Vec<ValidInterval>>::new();
            for (term, valid) in std::mem::take(entries) {
                by_term.entry(term).or_default().push(valid);
            }
            for (term, ranges) in by_term {
                entries.extend(
                    ValidInterval::union(ranges)
                        .into_iter()
                        .map(|valid| (term.clone(), valid)),
                );
            }
        }
        Ok(names)
    }

    // A native node can have an authorized external spelling during only part
    // of its lifetime. Slice there, and at exported premise boundaries, so a
    // historical projection at t uses the same name and proof as a point read.
    fn slices(
        &self,
        f: &FactRecord,
        leaves: &[FactId],
        sources: &Sources,
    ) -> Result<Vec<ValidInterval>> {
        let mut cuts = BTreeSet::from([f.valid.start()]);
        let mut cut = |valid: ValidInterval| {
            if f.valid.contains(valid.start()) {
                cuts.insert(valid.start());
            }
            if let Some(t) = valid.end()
                && f.valid.contains(t)
            {
                cuts.insert(t);
            }
        };
        if !self.stored.contains_key(&f.handle.id)
            || self
                .physical
                .get(&f.handle.id)
                .is_none_or(|root| root.subject != f.subject || root.object != f.object)
        {
            let obj = if let Ok(Value::Node(n)) = f.object.decode(None) {
                Some(n)
            } else {
                None
            };
            for n in std::iter::once(f.subject).chain(obj) {
                if let Some(entries) = self.named.get(&n) {
                    for (_, v) in entries {
                        cut(*v);
                    }
                }
            }
        }
        for leaf in leaves {
            let ranges = sources
                .get(leaf)
                .ok_or_else(|| bind_err(ORIGIN, "missing authorized premise"))?;
            for (v, _) in ranges {
                cut(*v);
            }
        }
        let mut cuts = cuts.into_iter().peekable();
        let mut out = Vec::new();
        while let Some(t) = cuts.next() {
            out.push(ValidInterval::new(
                t,
                cuts.peek().copied().or(f.valid.end()),
            )?);
        }
        Ok(out)
    }
    fn display_trust(&self, f: &FactRecord) -> TrustTier {
        if self.stored.contains_key(&f.handle.id) {
            return TrustTier::ExternalUntrusted;
        }
        let obj = if let Ok(Value::Node(n)) = f.object.decode(None) {
            Some(n)
        } else {
            None
        };
        let external = std::iter::once(f.subject).chain(obj).any(|n| {
            matches!(n, NodeId::Entity(_))
                && self.named.get(&n).is_some_and(|entries| {
                    entries
                        .iter()
                        .any(|(_, v)| v.intersection(f.valid) == Some(f.valid))
                })
        });
        if external {
            TrustTier::ExternalUntrusted
        } else {
            f.handle.trust
        }
    }
    fn name(&self, model: &Model<'_>, n: NodeId, v: ValidInterval) -> Result<Term> {
        if let NodeId::Concept(c) = n {
            let name = model
                .schema
                .tbox
                .classes
                .get(&u64::from_be_bytes(c.to_be_bytes()))
                .ok_or_else(|| bind_err(ORIGIN, "visible class has no registered IRI"))?;
            return Ok(Term::Iri(catalog_iri("class", name)));
        }
        if let Some(entries) = self.named.get(&n) {
            let mut ts = entries
                .iter()
                .filter(|(_, valid)| valid.intersection(v) == Some(v))
                .map(|(t, _)| t);
            if let Some(t) = ts.next() {
                if ts.any(|other| other != t) {
                    return Err(bind_err(ORIGIN, "conflicting visible resource names"));
                }
                return Ok(t.clone());
            }
        }
        Ok(Term::Blank(format!("n{}", crate::wire::node_hex(n))))
    }
    async fn triple(
        &self,
        host: &OntoBase,
        branch: &BranchName,
        model: &Model<'_>,
        f: &FactRecord,
    ) -> Result<Triple> {
        if let (Some(terms), Some(root)) = (
            self.stored.get(&f.handle.id),
            self.physical.get(&f.handle.id),
        ) && f.object == root.object
        {
            let subject = if f.subject == root.subject {
                terms.triple.subject.clone()
            } else {
                self.name(model, f.subject, f.valid)?
            };
            return Ok(Triple {
                subject,
                predicate: model.property(f.predicate)?.0,
                object: terms.triple.object.clone(),
            });
        }
        let (iri, ty) = model.property(f.predicate)?;
        let scale = match ty {
            Datatype::Decimal128 { scale } => Some(
                DecimalScale::new(scale)
                    .map_err(|_| bind_err(ORIGIN, "invalid predicate scale"))?,
            ),
            _ => None,
        };
        let datatype = |local: &str, value: String| Term::Literal {
            lexical: value,
            datatype: format!("{}{local}", rdf::XSD),
        };
        let obj = match (
            ty,
            f.object
                .decode(scale)
                .map_err(|_| bind_err(ORIGIN, "invalid physical value"))?,
        ) {
            (Datatype::Node, Value::Node(n)) => self.name(model, n, f.valid)?,
            (Datatype::Int64, Value::Int64(n)) => datatype("integer", n.to_string()),
            (Datatype::Bool, Value::Bool(v)) => datatype("boolean", v.to_string()),
            (Datatype::TimestampNs, Value::TimestampNs(t)) => {
                datatype("dateTime", rdf::timestamp_lexical(t))
            }
            (Datatype::Float64, Value::Float64(v)) => datatype(
                "double",
                if v.is_nan() {
                    "NaN".into()
                } else if v == f64::INFINITY {
                    "INF".into()
                } else if v == f64::NEG_INFINITY {
                    "-INF".into()
                } else {
                    v.to_string()
                },
            ),
            (Datatype::Decimal128 { .. }, Value::Decimal128(d)) => {
                let n = d.coefficient();
                let s = usize::from(d.scale().get());
                let mut v = format!("{:0width$}", n.unsigned_abs(), width = s + 1);
                if s > 0 {
                    v.insert(v.len() - s, '.');
                }
                if n < 0 {
                    v.insert(0, '-');
                }
                datatype("decimal", v)
            }
            (Datatype::Utf8, Value::ShortStr(s)) => datatype("string", s.to_string()),
            (Datatype::Utf8, Value::DictRef(id)) => {
                datatype("string", host.storage().resolve_text(branch, id).await?)
            }
            _ => {
                return Err(bind_err(
                    ORIGIN,
                    "visible value conflicts with registered datatype",
                ));
            }
        };
        Ok(Triple {
            subject: self.name(model, f.subject, f.valid)?,
            predicate: iri,
            object: obj,
        })
    }
}
struct Exchange {
    graph: Vec<Visible>,
    assertions: Vec<Assertion>,
    remaining: ReasoningBudget,
    epoch: CommitEpoch,
}
impl Exchange {
    fn add(
        &mut self,
        assertion: Assertion,
        valid: ValidInterval,
        trust: TrustTier,
        witnesses: Vec<Witness>,
    ) -> Result<()> {
        let encoded =
            serde_json::to_vec(&assertion.triple).map_err(|_| bind_err(ORIGIN, "term encoding"))?;
        let cost = encoded
            .len()
            .saturating_mul(2)
            .saturating_add(512)
            .saturating_add(witnesses.len().saturating_mul(128));
        for (resource, required, left) in [
            ("RDF projection bytes", cost, &mut self.remaining.max_bytes),
            ("RDF projection rows", 1, &mut self.remaining.max_candidates),
        ] {
            *left = left.checked_sub(required).ok_or(Error::ReasoningBudget {
                epoch: self.epoch,
                stratum: None,
                rule: None,
                resource,
                used: required,
                limit: *left,
            })?;
        }
        self.graph.push(Visible {
            triple: assertion.triple.clone(),
            interval: valid,
            trust,
            witnesses,
        });
        self.assertions.push(assertion);
        Ok(())
    }
}
fn meta(f: &FactRecord, id: Term, source_epoch: CommitEpoch, stored: Option<&Stored>) -> Metadata {
    let origin = stored.and_then(|s| s.metadata.as_ref());
    Metadata {
        id,
        kind: f.handle.kind,
        source_commit: origin.map_or(source_epoch.0, |m| m.source_commit),
        namespace: f.handle.namespace.to_string(),
        valid_start: f.valid.start().0,
        valid_end: f.valid.end().map(|t| t.0),
        confidence_bits: f.confidence.to_bits(),
        policy_refs: f.handle.policy_tags.iter().map(|p| policy_iri(p)).collect(),
        premises: vec![],
        source: origin.and_then(|m| m.source.clone()),
        reported_trust: origin.map_or(f.handle.trust, |m| m.reported_trust),
    }
}

async fn model_at(
    host: &OntoBase,
    branch: &BranchName,
    commit: Option<CommitEpoch>,
) -> Result<OntologyDefinition> {
    let snap = host.catalog().read_manifest(branch, commit).await?;
    if &snap.branch != branch
        || commit.is_some_and(|epoch| snap.commit != epoch)
        || snap.segment_checkpoint > snap.commit
    {
        return Err(Error::PermissionDenied.into());
    }
    let bytes = host
        .catalog()
        .read_ontology(branch.tenant, snap.schema)
        .await?
        .ok_or_else(|| crate::invalid("schema", "define an ontology before writing facts"))?;
    if bytes.len() > 8 << 20 {
        return Err(crate::invalid("schema", "projection budget exceeded").into());
    }
    let model = OntologyDefinition::from_bytes(&bytes)
        .map_err(|_| crate::invalid("schema", "invalid pinned ontology"))?;
    if model.epoch != snap.schema.0 {
        return Err(Error::PermissionDenied.into());
    }
    Ok(model)
}

// Check scope before consulting the catalog or looking up a cached projection.
// The query engine also checks protected evidence when it opens the snapshot.
async fn authorized_query(host: &OntoBase, ctx: &AuthContext) -> Result<QueryEngine> {
    host.security().authorize_rdf_scope(ctx).await?;
    Ok(host.query_engine(Default::default())?)
}

async fn exchange(
    host: &OntoBase,
    query: &QueryEngine,
    ctx: AuthContext,
    inferred: bool,
    portable: bool,
    limit: ReasoningBudget,
    view: ontobase_query::GovernanceView,
) -> Result<Exchange> {
    let epoch = ctx.snapshot.commit;
    let branch = ctx.snapshot.branch.clone();
    let schema = model_at(host, &branch, Some(epoch)).await?;
    let model = Model::new(&schema)?;
    let mut session = query.open_rdf_with_view(ctx, limit, view).await?;
    let rows = session.materialize(&BTreeSet::new()).await?;
    let names = Names::new(&rows)?;
    let mut out = Exchange {
        graph: vec![],
        assertions: vec![],
        remaining: session.remaining_budget()?,
        epoch,
    };
    let mut roots = Sources::new();
    for root in &rows.stated {
        for valid in names.slices(root, &[], &roots)? {
            let f = &FactRecord {
                valid,
                ..root.clone()
            };
            if portable && f.props_ref.is_some() {
                return Err(bind_err(
                    ORIGIN,
                    "visible PropsRef lacks a portable field mapping",
                ));
            }
            let id = names
                .stored
                .get(&f.handle.id)
                .and_then(|s| s.metadata.as_ref())
                .filter(|m| {
                    m.valid_start == f.valid.start().0 && m.valid_end == f.valid.end().map(|t| t.0)
                })
                .map_or_else(|| new_id(f.handle.id, f.valid, 0), |m| m.id.clone());
            roots
                .entry(f.handle.id)
                .or_default()
                .push((f.valid, id.clone()));
            let a = Assertion {
                triple: names.triple(host, &branch, &model, f).await?,
                metadata: Some(meta(f, id, epoch, names.stored.get(&f.handle.id))),
                span: ORIGIN,
            };
            out.add(
                a,
                f.valid,
                names.display_trust(f),
                vec![witness(f.handle.id)],
            )?;
        }
    }
    if !inferred {
        return Ok(out);
    }
    // Keep original order among slices of the same conclusion. Each proof
    // previously searched every visible conclusion, including unrelated IDs.
    let mut by_head = std::collections::HashMap::<_, Vec<_>>::new();
    if !rows.proofs.is_empty() {
        for row in &rows.closure {
            by_head.entry(row.handle.id).or_default().push(row);
        }
    }
    let mut proof_number = 0usize;
    for p in &rows.proofs {
        if !p.explanation.complete || p.confidence.len() != p.explanation.proofs.len() {
            return Err(bind_err(ORIGIN, "incomplete authorized proof set"));
        }
        for (proof, score) in p.explanation.proofs.iter().zip(p.confidence.iter()) {
            let extra = by_head
                .get(&p.head)
                .into_iter()
                .flatten()
                .copied()
                .find(|f| {
                    f.handle.id == p.head
                        && f.subject == p.triple.subject
                        && f.predicate == p.triple.predicate
                        && f.object == p.triple.object
                        && f.valid.contains(p.valid.start())
                })
                .ok_or_else(|| bind_err(ORIGIN, "no visible conclusion"))?;
            if extra.handle.kind == FactKind::Stated {
                continue;
            }
            let mut f = extra.clone();
            f.valid = p.valid;
            f.confidence = *score;
            f.handle.trust = proof.trust;
            for valid in names.slices(&f, &proof.leaves, &roots)? {
                f.valid = valid;
                let mut m = meta(&f, new_id(p.head, valid, proof_number + 1), epoch, None);
                m.premises = premise_refs(&proof.leaves, valid, &roots)?;
                out.add(
                    Assertion {
                        triple: names.triple(host, &branch, &model, &f).await?,
                        metadata: Some(m),
                        span: ORIGIN,
                    },
                    valid,
                    names.display_trust(&f),
                    proof.leaves.iter().copied().map(witness).collect(),
                )?;
                proof_number += 1;
            }
        }
    }
    for (row, path) in &rows.rewrites {
        let leaves = std::iter::once(row.handle.id)
            .chain(path.iter().map(|h| h.id))
            .collect::<Vec<_>>();
        for valid in names.slices(row, &leaves, &roots)? {
            let f = &FactRecord {
                valid,
                ..row.clone()
            };
            let witnesses = leaves.iter().copied().map(witness).collect();
            let refs = premise_refs(&leaves, valid, &roots)?;
            let mut projection = meta(
                f,
                new_id(f.handle.id, f.valid, proof_number + 1),
                epoch,
                None,
            );
            proof_number += 1;
            projection.kind = FactKind::Inferred;
            projection.premises = refs;
            out.add(
                Assertion {
                    triple: names.triple(host, &branch, &model, f).await?,
                    metadata: Some(projection),
                    span: ORIGIN,
                },
                f.valid,
                names.display_trust(f),
                witnesses,
            )?;
        }
    }
    Ok(out)
}

fn premise_refs(ids: &[FactId], valid: ValidInterval, roots: &Sources) -> Result<Vec<Term>> {
    ids.iter()
        .map(|id| {
            roots
                .get(id)
                .and_then(|parts| {
                    parts
                        .iter()
                        .find(|(v, _)| v.intersection(valid) == Some(valid))
                })
                .map(|(_, name)| name.clone())
                .ok_or_else(|| bind_err(ORIGIN, "incomplete authorized premise"))
        })
        .collect()
}

pub async fn export_rdf(
    db: &Embedded,
    ctx: AuthContext,
    format: Format,
    inferred: bool,
) -> Result<Vec<u8>> {
    export_rdf_with_view(
        db,
        ctx,
        format,
        inferred,
        ontobase_query::GovernanceView::Global,
    )
    .await
}
pub async fn export_rdf_with_view(
    db: &Embedded,
    ctx: AuthContext,
    format: Format,
    inferred: bool,
    view: ontobase_query::GovernanceView,
) -> Result<Vec<u8>> {
    export_rdf_bounded_with_view(db, ctx, format, inferred, budget(), view).await
}
pub async fn export_rdf_bounded(
    db: &Embedded,
    ctx: AuthContext,
    format: Format,
    inferred: bool,
    limit: ReasoningBudget,
) -> Result<Vec<u8>> {
    export_rdf_bounded_with_view(
        db,
        ctx,
        format,
        inferred,
        limit,
        ontobase_query::GovernanceView::Global,
    )
    .await
}
pub async fn export_rdf_bounded_with_view(
    db: &Embedded,
    ctx: AuthContext,
    format: Format,
    inferred: bool,
    limit: ReasoningBudget,
    view: ontobase_query::GovernanceView,
) -> Result<Vec<u8>> {
    check_ctx(db, &ctx)?;
    export_rdf_on_host_with_view(&db.host(), ctx, format, inferred, limit, view).await
}

/// Export the authorized RDF snapshot through the supplied host's plugins.
pub async fn export_rdf_on_host_with_view(
    host: &OntoBase,
    ctx: AuthContext,
    format: Format,
    inferred: bool,
    limit: ReasoningBudget,
    view: ontobase_query::GovernanceView,
) -> Result<Vec<u8>> {
    let started = Instant::now();
    let query = authorized_query(host, &ctx).await?;
    let graph = exchange(host, &query, ctx, inferred, true, limit, view).await?;
    let bytes = rdf::serialize(format, &encode(&graph.assertions)?)?;
    if bytes.len() > graph.remaining.max_bytes {
        return Err(Error::ReasoningBudget {
            epoch: graph.epoch,
            stratum: None,
            rule: None,
            resource: "RDF output bytes",
            used: bytes.len(),
            limit: graph.remaining.max_bytes,
        }
        .into());
    }
    if started.elapsed() >= limit.timeout {
        return Err(Error::Timeout {
            operation: "RDF export",
            timeout: limit.timeout,
        }
        .into());
    }
    Ok(bytes)
}
pub async fn sparql(db: &Embedded, ctx: AuthContext, source: &str) -> Result<serde_json::Value> {
    sparql_with_view(db, ctx, source, ontobase_query::GovernanceView::Global).await
}
pub async fn sparql_with_view(
    db: &Embedded,
    ctx: AuthContext,
    source: &str,
    view: ontobase_query::GovernanceView,
) -> Result<serde_json::Value> {
    sparql_bounded_with_view(db, ctx, source, budget(), view).await
}
pub async fn sparql_bounded(
    db: &Embedded,
    ctx: AuthContext,
    source: &str,
    limit: ReasoningBudget,
) -> Result<serde_json::Value> {
    sparql_bounded_with_view(
        db,
        ctx,
        source,
        limit,
        ontobase_query::GovernanceView::Global,
    )
    .await
}
pub async fn sparql_bounded_with_view(
    db: &Embedded,
    ctx: AuthContext,
    source: &str,
    limit: ReasoningBudget,
    view: ontobase_query::GovernanceView,
) -> Result<serde_json::Value> {
    sparql_with_options(db, ctx, source, limit, view, Default::default()).await
}
#[derive(Clone, Copy, Debug)]
pub struct SparqlExecutionOptions {
    pub timeout: std::time::Duration,
}
impl Default for SparqlExecutionOptions {
    fn default() -> Self {
        Self {
            timeout: std::time::Duration::from_secs(10),
        }
    }
}
struct PointIndex {
    index: std::sync::Arc<language::IndexedRdfGraph>,
    remaining: ReasoningBudget,
}

async fn point_ticket(
    host: &OntoBase,
    query: &QueryEngine,
    ctx: &AuthContext,
    view: ontobase_query::GovernanceView,
    limit: ReasoningBudget,
) -> Result<Option<CacheTicket>> {
    if ctx.snapshot.valid_at.is_none() {
        return Ok(None);
    }
    let ticket = query
        .cache_ticket(ctx, view, limit, [3, 0, 0, 0, 0, 0])
        .await?
        .filter(|t| t.mode() == CacheMode::Projection);
    if ticket.is_some() && view == ontobase_query::GovernanceView::Global {
        let model = model_at(host, &ctx.snapshot.branch, Some(ctx.snapshot.commit)).await?;
        if !model.rbox.functional.is_empty() || !model.tbox.disjoint_classes.is_empty() {
            return Ok(None);
        }
    }
    Ok(ticket)
}

pub async fn sparql_with_options(
    db: &Embedded,
    ctx: AuthContext,
    source: &str,
    limit: ReasoningBudget,
    view: ontobase_query::GovernanceView,
    execution: SparqlExecutionOptions,
) -> Result<serde_json::Value> {
    check_ctx(db, &ctx)?;
    sparql_on_host_with_options(&db.host(), ctx, source, limit, view, execution).await
}

/// Execute SPARQL against the host's global view with the default budgets.
pub async fn sparql_on_host(
    host: &OntoBase,
    ctx: AuthContext,
    source: &str,
) -> Result<serde_json::Value> {
    sparql_on_host_with_options(
        host,
        ctx,
        source,
        budget(),
        ontobase_query::GovernanceView::Global,
        Default::default(),
    )
    .await
}

/// Execute SPARQL over the caller's pinned snapshot, honoring the host's
/// authorization policy and any registered point-projection cache.
pub async fn sparql_on_host_with_options(
    host: &OntoBase,
    ctx: AuthContext,
    source: &str,
    mut limit: ReasoningBudget,
    view: ontobase_query::GovernanceView,
    execution: SparqlExecutionOptions,
) -> Result<serde_json::Value> {
    if execution.timeout.is_zero() || execution.timeout > std::time::Duration::from_secs(60) {
        return Err(bind_err(
            ORIGIN,
            "SPARQL timeout must be positive and at most 60 seconds",
        ));
    }
    let deadline = execution
        .timeout
        .min(limit.timeout)
        .min(ReasoningBudget::default().timeout);
    let expired = || Error::Timeout {
        operation: "SPARQL",
        timeout: deadline,
    };
    let start = Instant::now();
    let job = async {
        let query = authorized_query(host, &ctx).await?;
        let q = language::parse(source)?;
        if q.max_path_depth() > limit.max_depth {
            return Err(Error::ReasoningBudget {
                epoch: ctx.snapshot.commit,
                rule: None,
                stratum: None,
                resource: "SPARQL path depth",
                limit: limit.max_depth,
                used: q.max_path_depth(),
            }
            .into());
        }
        let point = ctx.snapshot.valid_at;
        let ticket = point_ticket(host, &query, &ctx, view, limit).await?;
        let held = match &ticket {
            Some(t) => t.lookup::<PointIndex>()?,
            None => None,
        };
        let (facts, remaining, mut graph_cache) = if let Some(hit) = held.as_ref() {
            (Vec::new(), hit.remaining, Some(hit.index.clone()))
        } else {
            limit.timeout = deadline.checked_sub(start.elapsed()).ok_or_else(expired)?;
            let mut data = exchange(host, &query, ctx, true, false, limit, view).await?;
            let graph = data
                .graph
                .iter()
                .map(|v| v.triple.clone())
                .collect::<Vec<_>>();
            let labels = rdf::canonical_labels(&graph)?;
            for v in &mut data.graph {
                for t in [&mut v.triple.subject, &mut v.triple.object] {
                    if let Term::Blank(n) = t {
                        *n = labels
                            .get(n)
                            .cloned()
                            .ok_or_else(|| bind_err(ORIGIN, "missing blank node mapping"))?;
                    }
                }
            }
            (data.graph, data.remaining, None)
        };
        let defaults = ontobase_query::join::JoinOptions::default();
        let options = ontobase_query::join::JoinOptions {
            timeout: deadline.checked_sub(start.elapsed()).ok_or_else(expired)?,
            max_visits: defaults.max_visits.min(remaining.max_candidates),
            max_bytes: defaults.max_bytes.min(remaining.max_bytes),
            max_rows: defaults.max_rows.min(remaining.max_derived),
            ..defaults
        };
        let out = language::evaluate_indexed(&q, &facts, point, options, &mut graph_cache)?;
        if start.elapsed() >= deadline {
            return Err(expired().into());
        }
        if let Some(t) = &ticket {
            t.check()?;
            if held.is_none()
                && let Some(index) = graph_cache
            {
                let charge = index.weight();
                t.retain(PointIndex { index, remaining }, charge)?;
            }
        }
        Ok(out)
    };
    tokio::runtime::Handle::try_current().map_err(|_| Error::Unsupported {
        operation: "SPARQL requires a Tokio timer",
    })?;
    let result = tokio::time::timeout(deadline, job)
        .await
        .map_err(|_| expired())?;
    // A synchronous final poll can outlast Tokio's timer without yielding.
    if start.elapsed() >= deadline {
        return Err(expired().into());
    }
    result
}
