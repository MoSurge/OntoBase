//! Schema-pinned extraction from versioned Passage evidence.
mod conflicts;
mod security;
pub use conflicts::SystemConflict;
mod transaction;
use crate::{
    ActionContext, OntoBase,
    grounding::{GroundQuery, ground_entities},
};
use ontobase_id::{
    Decimal128, EntityId, Value,
    dictionary::{fingerprint, first_id},
};
use ontobase_metamodel::{
    AnchorKind, CompiledOntology, Datatype, ExtractionMapping, Literal, OntologyDefinition,
};
use ontobase_segment::{graph::GraphBudget, search::SnapshotSearch};
use ontobase_traits::*;
pub(crate) use security::{protected_source_security_with_analyzers, source_spans};
pub use security::{source_security, source_security_with_analyzers};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::poll_fn,
    ops::Bound,
    sync::Arc,
    time::Duration,
};
use transaction::*;

const GRAPH: GraphBudget = GraphBudget {
    max_segments: 8,
    max_nodes: 16384,
    max_edges: 65536,
};
fn invalid(field: &'static str, reason: impl ToString) -> Error {
    Error::InvalidInput {
        field,
        reason: reason.to_string(),
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExtractionPolicy {
    pub identity: PredId,
    pub source: PredId,
    pub witness: PredId,
    pub pending: PredId,
    pub conflict: PredId,
}
impl From<ExtractionMapping> for ExtractionPolicy {
    fn from(m: ExtractionMapping) -> Self {
        Self {
            identity: PredId::new(m.identity),
            source: PredId::new(m.source),
            witness: PredId::new(m.witness),
            pending: PredId::new(m.pending),
            conflict: PredId::new(m.conflict),
        }
    }
}
#[derive(Clone, Debug)]
pub struct ExtractionRequest {
    pub target_class: u64,
    pub passage: NodeId,
    pub body_fact: FactId,
    pub document: Vec<u8>,
    pub query: String,
    pub vector: Option<Vec<f32>>,
    pub idempotency_key: String,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExtractionDisposition {
    Created,
    Merged,
    Pending,
    Conflict,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExtractionOutcome {
    pub subject: NodeId,
    pub commit: CommitEpoch,
    pub disposition: ExtractionDisposition,
}

pub(crate) async fn encoded(
    storage: &dyn StorageBackend,
    branch: &BranchName,
    texts: &mut BTreeMap<u64, String>,
    t: &Datatype,
    v: &Literal,
) -> Result<EncodedValue> {
    let r = match v {
        Literal::Int64(x) => EncodedValue::int64(*x),
        Literal::Float64(x) => EncodedValue::float64(*x),
        Literal::TimestampNs(x) => EncodedValue::timestamp_ns(TimestampNs(*x)),
        Literal::Bool(x) => EncodedValue::boolean(*x),
        Literal::Node(x) => EncodedValue::node(
            NodeId::from_be_bytes(x.to_be_bytes()).map_err(|e| invalid("node", e))?,
        ),
        Literal::Decimal128(x) => {
            let Datatype::Decimal128 { scale } = t else {
                return Err(invalid("decimal", "missing fixed scale"));
            };
            let s = DecimalScale::new(*scale).map_err(|e| invalid("scale", e))?;
            let d = Decimal128::new(
                x.parse()
                    .map_err(|_| invalid("decimal", "invalid coefficient"))?,
                s,
            )
            .map_err(|e| invalid("decimal", e))?;
            EncodedValue::decimal128(d, Some(s)).map_err(|e| invalid("decimal", e))?
        }
        Literal::Utf8(x) => {
            if let Some(value) = EncodedValue::inline_text(x) {
                return Ok(value);
            }
            if let Some(id) = storage.lookup_text_id(branch, x).await? {
                return Ok(EncodedValue::dict_ref(id));
            }
            for step in 0..1024u64 {
                let id = first_id(fingerprint(x)).wrapping_add(step);
                if let Some(previous) = texts.get(&id) {
                    if previous == x {
                        return Ok(EncodedValue::dict_ref(id));
                    }
                    continue;
                }
                match storage.resolve_text(branch, id).await {
                    Err(Error::NotFound { .. }) => {
                        texts.insert(id, x.clone());
                        return Ok(EncodedValue::dict_ref(id));
                    }
                    Ok(previous) if previous == *x => return Ok(EncodedValue::dict_ref(id)),
                    Err(e) => return Err(e),
                    Ok(_) => {}
                }
            }
            return Err(invalid("dictionary", "collision budget exhausted"));
        }
    };
    Ok(r)
}
async fn rows(mut stream: FactStream, control: &ActionControl) -> Result<Vec<FactRecord>> {
    let mut out = Vec::new();
    while let Some(row) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        control.check()?;
        if out.len() >= GRAPH.max_edges {
            return Err(invalid("extraction", "scan budget exceeded"));
        }
        out.push(row?.fact);
    }
    Ok(out)
}
async fn subject_rows(
    storage: &dyn StorageBackend,
    view: &SnapshotView,
    subject: NodeId,
    control: &ActionControl,
) -> Result<Vec<FactRecord>> {
    let bound = |predicate, object| {
        Bound::Included(SpoKey {
            kind: FactKind::Stated,
            subject,
            predicate: PredId::new(predicate),
            object,
        })
    };
    let min = ConceptId::new(0, 0).map_err(|e| invalid("node", e))?;
    rows(
        storage
            .scan_spo(
                SpoRange {
                    start: bound(0, EncodedValue::node(NodeId::Concept(min))),
                    end: bound(u32::MAX, EncodedValue::dict_ref(u64::MAX)),
                },
                view.clone(),
            )
            .await?,
        control,
    )
    .await
}
async fn model(
    host: &OntoBase,
    ctx: &AuthContext,
    expected: Option<&ExtractionPolicy>,
) -> Result<CompiledOntology> {
    let point = host
        .catalog()
        .read_manifest(&ctx.snapshot.branch, Some(ctx.snapshot.commit))
        .await?;
    if point.commit != ctx.snapshot.commit || ctx.snapshot.valid_at.is_none() {
        return Err(invalid(
            "snapshot",
            "pin an exact source epoch and valid instant",
        ));
    }
    let b = host
        .catalog()
        .read_ontology(ctx.snapshot.branch.tenant, point.schema)
        .await?
        .ok_or(Error::Unsupported {
            operation: "published extraction schema",
        })?;
    if b.len() > 8 << 20 {
        return Err(invalid("model", "schema budget exceeded"));
    }
    let m = OntologyDefinition::from_bytes(&b).map_err(|e| invalid("model", e))?;
    if m.epoch != point.schema.0
        || m.extraction.is_none()
        || expected.is_some_and(|p| m.extraction.map(ExtractionPolicy::from).as_ref() != Some(p))
    {
        return Err(Error::PermissionDenied);
    }
    m.compile(Default::default())
        .map_err(|e| invalid("model", e))
}
fn classes(facts: &[AliasFact], model: &CompiledOntology) -> BTreeSet<u64> {
    facts
        .iter()
        .filter(|r| r.fact.predicate.get() == model.definition().abox.type_predicate)
        .filter_map(|r| match r.fact.object.decode(None) {
            Ok(Value::Node(NodeId::Concept(c))) => Some(u64::from_be_bytes(c.to_be_bytes())),
            _ => None,
        })
        .collect()
}
async fn source(
    host: &OntoBase,
    ctx: &AuthContext,
    r: ExtractionSource,
    m: &CompiledOntology,
) -> Result<FactRecord> {
    let ancestry = host
        .storage()
        .extraction_sources(&ctx.snapshot, &[r.body])
        .await?;
    if !matches!(ancestry.as_slice(),[roots] if roots.is_empty()) {
        return Err(Error::PermissionDenied);
    }
    let view = SnapshotSearch::open_with_analyzers(
        host.storage(),
        host.catalog(),
        host.security(),
        ctx,
        GRAPH,
        host.text_analyzers().clone(),
    )
    .await?;
    let found = view.source_witness(r.passage, r.body);
    let [body] = found.as_slice() else {
        return Err(Error::PermissionDenied);
    };
    let eligible = m
        .definition()
        .anchors
        .iter()
        .filter(|a| matches!(a.kind, AnchorKind::FullText) && a.predicate == body.predicate.get())
        .map(|a| a.owner_class)
        .collect::<Vec<_>>();
    if eligible.is_empty() {
        return Err(Error::PermissionDenied);
    }
    let types = classes(&host.alias_facts(ctx, r.passage).await?, m);
    if !types
        .iter()
        .any(|t| eligible.iter().any(|p| m.classes().is_subtype(*t, *p)))
    {
        return Err(Error::PermissionDenied);
    }
    Ok(body.clone())
}

struct Resolution {
    disposition: ExtractionDisposition,
    targets: Vec<NodeId>,
    evidence: BTreeMap<NodeId, BTreeSet<FactId>>,
}
async fn resolve(
    host: &OntoBase,
    ctx: &mut ActionContext<'_>,
    req: &ExtractionRequest,
    identity: EncodedValue,
    policy: &ExtractionPolicy,
    model: &CompiledOntology,
    control: &ActionControl,
) -> Result<Resolution> {
    let def = model.definition();
    let dense = if let Some(v) = &req.vector {
        let matches = def
            .anchors
            .iter()
            .filter(|a| {
                matches!(a.kind,AnchorKind::Dense{dimensions} if dimensions as usize==v.len())
                    && model.classes().is_subtype(req.target_class, a.owner_class)
            })
            .collect::<Vec<_>>();
        let [a] = matches.as_slice() else {
            return Err(invalid(
                "dense",
                "expected one configured model of this dimension",
            ));
        };
        Some((PredId::new(a.predicate), a.model.clone(), v.clone()))
    } else {
        None
    };
    let recall = ground_entities(
        host,
        ctx,
        &GroundQuery {
            text: (!req.query.is_empty()).then(|| req.query.clone()),
            dense,
        },
        &[req.target_class],
        100,
    )
    .await?;
    let raw = rows(
        host.storage()
            .scan_osp(
                OspRange {
                    kind: FactKind::Stated,
                    object: identity,
                    start: Bound::Unbounded,
                    end: Bound::Unbounded,
                },
                ctx.context().snapshot.clone(),
            )
            .await?,
        control,
    )
    .await?;
    let ident = raw
        .into_iter()
        .filter(|r| r.predicate == policy.identity && matches!(r.subject, NodeId::Entity(_)))
        .collect::<Vec<_>>();
    let mask = host
        .security()
        .filter_facts(
            ctx.context(),
            &ident.iter().map(|r| r.handle.clone()).collect::<Vec<_>>(),
        )
        .await?;
    if mask.max().is_some_and(|i| i as usize >= ident.len()) {
        return Err(Error::PermissionDenied);
    }
    let mut evidence = BTreeMap::<NodeId, BTreeSet<FactId>>::new();
    for hit in &recall {
        evidence
            .entry(hit.entity)
            .or_default()
            .extend(hit.evidence.iter().map(|h| h.id));
    }
    let mut exact = BTreeSet::new();
    let mut conflicts = BTreeSet::new();
    let mut uncertain = BTreeSet::new();
    for i in mask {
        let entity = ident[i as usize].subject;
        let facts = ctx.alias_facts(entity).await?;
        if !facts
            .iter()
            .any(|a| a.fact.handle.id == ident[i as usize].handle.id)
        {
            continue;
        }
        let root = evidence.entry(entity).or_default();
        root.insert(ident[i as usize].handle.id);
        for a in facts
            .iter()
            .filter(|a| a.fact.predicate.get() == def.abox.type_predicate)
        {
            root.insert(a.fact.handle.id);
            root.extend(a.path.iter().map(|h| h.id));
        }
        let c = classes(&facts, model);
        if c.iter().any(|existing| {
            def.tbox.disjoint_classes.iter().any(|&(a, b)| {
                (model.classes().is_subtype(*existing, a)
                    && model.classes().is_subtype(req.target_class, b))
                    || (model.classes().is_subtype(*existing, b)
                        && model.classes().is_subtype(req.target_class, a))
            })
        }) {
            conflicts.insert(entity);
        } else if c
            .iter()
            .any(|existing| model.classes().is_subtype(*existing, req.target_class))
        {
            exact.insert(entity);
        } else {
            uncertain.insert(entity);
        }
    }
    use ExtractionDisposition::*;
    if !conflicts.is_empty() {
        return Ok(Resolution {
            disposition: Conflict,
            targets: conflicts.into_iter().collect(),
            evidence,
        });
    }
    if exact.len() == 1 && uncertain.is_empty() {
        return Ok(Resolution {
            disposition: Merged,
            targets: exact.into_iter().collect(),
            evidence,
        });
    }
    uncertain.extend(exact);
    uncertain.extend(
        recall
            .into_iter()
            .filter(|hit| hit.entity != req.passage)
            .map(|h| h.entity),
    );
    Ok(Resolution {
        disposition: if uncertain.is_empty() {
            Created
        } else {
            Pending
        },
        targets: uncertain.into_iter().collect(),
        evidence,
    })
}

/// Bound async plugin reads, including pending futures. Once a backend receives
/// the final commit it owns the outcome and checks cancellation under its lock.
#[derive(Default)]
struct Admission(std::sync::atomic::AtomicBool);
impl Admission {
    async fn drive<T>(
        &self,
        control: &ActionControl,
        future: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        use std::sync::atomic::Ordering;
        let mut future = std::pin::pin!(future);
        loop {
            if self.0.load(Ordering::Acquire) {
                return future.await;
            }
            control.check()?;
            let tick = control.remaining().min(Duration::from_millis(20));
            if let Ok(result) = tokio::time::timeout(tick, future.as_mut()).await {
                return result;
            }
        }
    }
    fn admit(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}
impl OntoBase {
    pub async fn extract(
        &self,
        ctx: &AuthContext,
        policy: &ExtractionPolicy,
        req: ExtractionRequest,
        control: ActionControl,
    ) -> Result<ExtractionOutcome> {
        self.extract_with_policy(ctx, Some(policy), req, control)
            .await
    }
    /// Resolve all reserved roles from the authenticated, pinned schema.
    pub async fn extract_configured(
        &self,
        ctx: &AuthContext,
        req: ExtractionRequest,
        control: ActionControl,
    ) -> Result<ExtractionOutcome> {
        self.extract_with_policy(ctx, None, req, control).await
    }
    async fn extract_with_policy(
        &self,
        ctx: &AuthContext,
        expected: Option<&ExtractionPolicy>,
        req: ExtractionRequest,
        control: ActionControl,
    ) -> Result<ExtractionOutcome> {
        let control = control.bounded(Duration::from_secs(30));
        let admission = Admission::default();
        admission
            .drive(
                &control,
                self.extract_candidate(ctx, expected, req, control.clone(), &admission),
            )
            .await
    }
    async fn extract_candidate(
        &self,
        ctx: &AuthContext,
        expected: Option<&ExtractionPolicy>,
        req: ExtractionRequest,
        control: ActionControl,
        admission: &Admission,
    ) -> Result<ExtractionOutcome> {
        control.check()?;
        if req.document.len() > 1 << 20
            || req.idempotency_key.is_empty()
            || req.idempotency_key.len() > 1024
            || req.query.len() > 65536
            || req
                .vector
                .as_ref()
                .is_some_and(|v| v.len() > 65536 || !v.iter().all(|x| x.is_finite()))
        {
            return Err(invalid("extraction", "invalid or excessive input"));
        }
        let class = ConceptId::from_be_bytes(req.target_class.to_be_bytes())
            .map_err(|_| invalid("target_class", "invalid class identifier"))?;
        self.security().authorize_grammar(ctx, class).await?;
        let m = model(self, ctx, expected).await?;
        let def = m.definition();
        let policy = &ExtractionPolicy::from(def.extraction.ok_or(Error::PermissionDenied)?);
        let key = receipt_key(ctx, "_sys_extract", &req.idempotency_key);
        authorize(self, ctx, &key, &[], &[]).await?;
        let fields = m
            .decode_extraction(req.target_class, &req.document)
            .map_err(|e| invalid("candidate", e))?;
        if fields.values().map(Vec::len).sum::<usize>() > 1024
            || fields.keys().any(|p| {
                [
                    *p == policy.source.get(),
                    *p == policy.witness.get(),
                    *p == policy.pending.get(),
                    *p == policy.conflict.get(),
                    Some(*p) == def.rbox.same_as,
                    *p == def.abox.type_predicate,
                ]
                .contains(&true)
            })
        {
            return Err(invalid(
                "candidate",
                "reserved role or field budget exceeded",
            ));
        }
        let source_ref = ExtractionSource {
            passage: req.passage,
            body: req.body_fact,
        };
        let body = source(self, ctx, source_ref, &m).await?;
        let digest = request_digest(ctx, def.epoch, &req);
        if let Some(saved) = self.storage().lookup_action_receipt(&key, digest).await? {
            let now = self
                .catalog()
                .read_manifest(&ctx.snapshot.branch, None)
                .await?;
            let mut current = ctx.clone();
            current.snapshot.commit = now.commit;
            self.security()
                .authorize_receipt_read(&current, &key)
                .await?;
            if now.schema.0 != def.epoch {
                return Err(Error::IdempotencyConflict);
            }
            source(self, &current, source_ref, &m).await?;
            return unpack(saved);
        }
        let mut texts = BTreeMap::new();
        let mut values = BTreeMap::new();
        for (p, vs) in fields {
            let datatype = &def
                .tbox
                .predicates
                .get(&p)
                .ok_or_else(|| invalid("predicate", "unknown"))?
                .datatype;
            let mut list = Vec::new();
            for v in vs {
                list.push(
                    encoded(
                        self.storage(),
                        &ctx.snapshot.branch,
                        &mut texts,
                        datatype,
                        &v,
                    )
                    .await?,
                );
            }
            values.insert(PredId::new(p), list);
        }
        let [identity] = values
            .get(&policy.identity)
            .map(Vec::as_slice)
            .unwrap_or_default()
        else {
            return Err(invalid(
                "identity",
                "one canonical identity value is required",
            ));
        };
        let mut decision = self
            .action_context(
                ctx.clone(),
                TrustTier::ExternalUntrusted,
                GRAPH,
                ReasoningBudget {
                    timeout: control.remaining(),
                    ..Default::default()
                },
            )
            .await?;
        let mut resolution =
            resolve(self, &mut decision, &req, *identity, policy, &m, &control).await?;
        let entity = if resolution.disposition == ExtractionDisposition::Merged {
            resolution.targets[0]
        } else {
            NodeId::Entity(
                EntityId::new(ctx.snapshot.branch.tenant.0, seq(&digest, b"entity"))
                    .map_err(|e| invalid("entity", e))?,
            )
        };
        let mut history = ctx.snapshot.clone();
        history.valid_at = None;
        let prior = subject_rows(self.storage(), &history, entity, &control).await?;
        if resolution.disposition != ExtractionDisposition::Merged && !prior.is_empty() {
            return Err(Error::PermissionDenied);
        }
        if resolution.disposition == ExtractionDisposition::Merged {
            let known = decision.alias_facts(entity).await?;
            for (p, new) in &values {
                if def.rbox.functional.contains(&p.get())
                    && known.iter().any(|old| {
                        old.fact.predicate == *p && new.iter().any(|x| *x != old.fact.object)
                    })
                {
                    let evidence = resolution.evidence.entry(entity).or_default();
                    for a in known.iter().filter(|a| a.fact.predicate == *p) {
                        evidence.insert(a.fact.handle.id);
                        evidence.extend(a.path.iter().map(|h| h.id));
                    }
                    resolution.disposition = ExtractionDisposition::Conflict;
                    break;
                }
            }
        }
        let subject = if resolution.disposition == ExtractionDisposition::Conflict {
            NodeId::Entity(
                EntityId::new(ctx.snapshot.branch.tenant.0, seq(&digest, b"diagnostic"))
                    .map_err(|e| invalid("entity", e))?,
            )
        } else {
            entity
        };
        let mut tx = Prepared::new(ctx, &body, source_ref, *policy, digest);
        if resolution.disposition == ExtractionDisposition::Conflict {
            // Semantic quarantine never waives integrity validation of the draft.
            let mut candidate = Prepared::new(ctx, &body, source_ref, *policy, digest);
            candidate.add(
                subject,
                PredId::new(def.abox.type_predicate),
                EncodedValue::node(NodeId::Concept(class)),
                &[],
            )?;
            for (&p, vs) in &values {
                for v in vs {
                    candidate.add(subject, p, *v, &[])?;
                }
            }
            check_shapes(self, ctx, &m, &candidate, &texts).await?;
            texts.clear();
            for target in resolution.targets {
                tx.guards = resolution
                    .evidence
                    .remove(&target)
                    .ok_or(Error::PermissionDenied)?
                    .into_iter()
                    .collect();
                tx.add(subject, policy.conflict, EncodedValue::node(target), &[])?;
            }
        } else {
            tx.add(
                subject,
                PredId::new(def.abox.type_predicate),
                EncodedValue::node(NodeId::Concept(class)),
                &prior,
            )?;
            for (p, vs) in values {
                for value in vs {
                    tx.add(subject, p, value, &prior)?;
                }
            }
            if resolution.disposition == ExtractionDisposition::Pending {
                for target in resolution.targets {
                    tx.guards = resolution
                        .evidence
                        .remove(&target)
                        .ok_or(Error::PermissionDenied)?
                        .into_iter()
                        .collect();
                    tx.add(subject, policy.pending, EncodedValue::node(target), &prior)?;
                }
            }
        }
        let output = pack(subject, resolution.disposition);
        let receipt = tx
            .commit(
                self, ctx, &m, key, digest, output, texts, control, admission,
            )
            .await?;
        unpack(receipt)
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;
    #[test]
    fn pending_plugin_reads_stop_and_an_admitted_transaction_returns_its_receipt() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                let admission = Admission::default();
                let short = ActionControl::new(Duration::from_millis(5));
                assert!(matches!(
                    admission
                        .drive(&short, std::future::pending::<Result<()>>())
                        .await,
                    Err(Error::Timeout { .. })
                ));
                let ctl = ActionControl::new(Duration::from_secs(2));
                let signal = ctl.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                    signal.cancel();
                });
                assert!(matches!(
                    admission
                        .drive(&ctl, std::future::pending::<Result<()>>())
                        .await,
                    Err(Error::Cancelled { .. })
                ));
                let short = ActionControl::new(Duration::from_millis(5));
                assert_eq!(
                    admission
                        .drive(&short, async {
                            admission.admit();
                            tokio::time::sleep(Duration::from_millis(25)).await;
                            Ok(CommitEpoch(9))
                        })
                        .await
                        .unwrap(),
                    CommitEpoch(9)
                );
            });
    }
}
