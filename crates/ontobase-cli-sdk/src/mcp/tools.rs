use super::{
    schema::{items, string},
    *,
};
use crate::wire::{node, node_hex, pred};
use base64::{Engine, engine::general_purpose::STANDARD};
use ontobase_metamodel::{AnchorKind, Datatype, MultimodalAnchor};
use ontobase_query::retrieval::{RetrievalRequest, TOKENIZER};
use ontobase_segment::search::{SearchHit, SnapshotSearch};
use serde_json::{Map, json};
use std::collections::BTreeSet;

pub(super) fn evidence(id: FactId, kind: FactKind, trust: TrustTier) -> Value {
    json!({"fact_id":node_hex(NodeId::Fact(id)),"kind":if kind==FactKind::Stated{"Stated"}else{"Inferred"},"trust":match trust{TrustTier::ExternalUntrusted=>"external_untrusted",TrustTier::UserDirect=>"user_direct",TrustTier::SystemVerified=>"system_verified"}})
}
fn model_id(a: &MultimodalAnchor) -> Result<u32> {
    a.physical_model_id
        .or_else(|| a.model.parse().ok())
        .ok_or(Error::Unsupported {
            operation: "catalog physical model binding",
        })
}
struct Hit {
    score: f64,
    concepts: BTreeSet<String>,
    proof: BTreeMap<FactId, Value>,
}

fn triple(f: &FactRecord) -> ReasoningTriple {
    ReasoningTriple {
        subject: f.subject,
        predicate: f.predicate,
        object: f.object,
    }
}
async fn proof_handles(
    ctx: &mut ActionContext<'_>,
    goal: ReasoningTriple,
) -> Result<Vec<FactHandle>> {
    let Some(view) = ctx.explain(goal, ExplainOptions::default()).await? else {
        return Ok(Vec::new());
    };
    let mut leaves = BTreeMap::new();
    let mut work = 0;
    for proof in &view.result.proofs {
        let mut pending = vec![proof.tree.as_ref()];
        while let Some(next) = pending.pop() {
            for p in &next.premises {
                work += 1;
                if work > GRAPH.max_edges {
                    return Err(invalid("proof", "grounding evidence budget exceeded"));
                }
                match p {
                    Evidence::Stated(f) => {
                        leaves.insert(f.handle.id, f.handle.clone());
                    }
                    Evidence::Inferred(child) => pending.push(child),
                }
            }
        }
    }
    Ok(leaves.into_values().collect())
}
pub(super) async fn ground(
    host: &OntoBase,
    ctx: &mut ActionContext<'_>,
    id: &str,
    args: &Value,
) -> Result<Value> {
    let query = &args["query"];
    let concepts: BTreeSet<_> = args["concepts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| {
            let n = node(
                v.as_str()
                    .ok_or_else(|| invalid("concept", "expected ID"))?,
            )?;
            match n {
                NodeId::Concept(_) => Ok(u64::from_be_bytes(n.to_be_bytes())),
                _ => Err(invalid("concept", "expected ConceptId")),
            }
        })
        .collect::<Result<_>>()?;
    let model = ctx.model().clone();
    let compiled = model
        .compile(Default::default())
        .map_err(|_| invalid("schema", "invalid pinned ontology"))?;
    if !concepts.iter().all(|c| model.tbox.classes.contains_key(c)) {
        return Err(invalid("concept", "unknown catalog class"));
    }
    let mut search = SnapshotSearch::open(
        host.storage(),
        host.catalog(),
        host.security(),
        ctx.context(),
        GRAPH,
    )
    .await?;
    // A backend may supply inferred media. Verify its authorized roots before
    // its geometry or text contributes to any score, including corpus statistics.
    let mut inferred = BTreeSet::new();
    search.restrict_fields(|f| {
        if f.handle.kind == FactKind::Inferred {
            inferred.insert(triple(f));
        }
        true
    });
    let mut roots = BTreeMap::new();
    for goal in inferred {
        let leaves = proof_handles(ctx, goal).await?;
        if !leaves.is_empty() {
            roots.insert(goal, leaves);
        }
    }
    search.restrict_fields(|f| f.handle.kind == FactKind::Stated || roots.contains_key(&triple(f)));
    let mut vectors = Vec::new();
    let mut requested = None;
    if let Some(dense) = query.get("dense") {
        requested = Some((
            pred(string(dense, "predicate")?)?.get(),
            string(dense, "model_id")?,
        ));
        for value in items(dense, "values")? {
            let n = value
                .as_f64()
                .ok_or_else(|| invalid("dense", "expected number"))? as f32;
            if !n.is_finite() {
                return Err(invalid("dense", "nonfinite f32"));
            }
            vectors.push(n);
        }
    }
    let mut dense_found = false;
    let mut rankings = Vec::<(u64, Vec<SearchHit>)>::new();
    for anchor in &model.anchors {
        let p = PredId::new(anchor.predicate);
        let rows = match anchor.kind {
            AnchorKind::FullText => {
                if let Some(text) = query["text"].as_str() {
                    let physical = model_id(anchor)?;
                    ctx.include_evidence(search.text_corpus_trust(p, physical));
                    search.text(p, physical, text, GRAPH.max_edges)?
                } else {
                    continue;
                }
            }
            AnchorKind::Dense { dimensions } => {
                if requested == Some((anchor.predicate, anchor.model.as_str())) {
                    if vectors.len() != dimensions as usize {
                        return Err(invalid("dense", "model dimension mismatch"));
                    }
                    dense_found = true;
                    search.grounded_vectors(p, model_id(anchor)?, &vectors, 8 << 20)?
                } else {
                    continue;
                }
            }
        };
        if rankings
            .iter()
            .map(|(_, r)| r.len())
            .sum::<usize>()
            .saturating_add(rows.len())
            > GRAPH.max_edges
        {
            return Err(invalid("grounding", "candidate budget exceeded"));
        }
        rankings.push((anchor.owner_class, rows));
    }
    if requested.is_some() && !dense_found {
        return Err(invalid("dense", "unknown model or predicate"));
    }
    let mut result = BTreeMap::<NodeId, Hit>::new();
    for (owner, rows) in rankings {
        for (position, hit) in rows.into_iter().enumerate() {
            ctx.include_evidence(hit.fact.handle.trust);
            let subject = hit.fact.subject;
            if !matches!(subject, NodeId::Entity(_)) {
                continue;
            }
            let mut proof = BTreeMap::new();
            let mut add = |h: &FactHandle| {
                proof.insert(h.id, evidence(h.id, h.kind, h.trust));
            };
            add(&hit.fact.handle);
            if let Some(leaves) = roots.get(&triple(&hit.fact)) {
                for h in leaves {
                    add(h);
                }
            }
            let mut classes = BTreeSet::new();
            for row in ctx.alias_facts(subject).await? {
                if row.fact.predicate.get() != model.abox.type_predicate {
                    continue;
                }
                if let Ok(ontobase_id::Value::Node(NodeId::Concept(c))) =
                    row.fact.object.decode(None)
                {
                    let raw = u64::from_be_bytes(c.to_be_bytes());
                    if compiled.classes().is_subtype(raw, owner) {
                        classes.insert(raw);
                        add(&row.fact.handle);
                        for link in &row.path {
                            add(link);
                        }
                    }
                }
            }
            if classes.is_empty()
                || (!concepts.is_empty()
                    && !classes.iter().any(|c| {
                        concepts
                            .iter()
                            .any(|p| compiled.classes().is_subtype(*c, *p))
                    }))
            {
                continue;
            }
            let item = result.entry(subject).or_insert_with(|| Hit {
                score: 0.0,
                concepts: BTreeSet::new(),
                proof: BTreeMap::new(),
            });
            item.score += 1.0 / (61.0 + position as f64);
            item.concepts
                .extend(classes.into_iter().map(|n| format!("{n:016x}")));
            item.proof.extend(proof);
        }
    }
    let mut results: Vec<_> = result.into_iter().collect();
    results.sort_by(|(a, x), (b, y)| y.score.total_cmp(&x.score).then(a.cmp(b)));
    let k = args["top_k"]
        .as_u64()
        .ok_or_else(|| invalid("top_k", "expected integer"))? as usize;
    let hits=results.into_iter().take(k).map(|(n,h)|json!({"entity":node_hex(n),"score":h.score,"concepts":h.concepts,"evidence":h.proof.into_values().collect::<Vec<_>>()})).collect::<Vec<_>>();
    Ok(json!({"context_id":id,"commit":ctx.context().snapshot.commit.0.to_string(),"hits":hits}))
}

pub(super) async fn expand(ctx: &mut ActionContext<'_>, id: &str, args: &Value) -> Result<Value> {
    let model = ctx.model();
    let mut request = RetrievalRequest::default();
    for seed in items(args, "seeds")? {
        request.seeds.push((
            node(string(seed, "id")?)?,
            seed["weight"]
                .as_f64()
                .ok_or_else(|| invalid("weight", "expected number"))?,
        ));
    }
    request
        .seed_evidence_predicates
        .push(PredId::new(model.abox.type_predicate));
    for (&p, property) in &model.tbox.predicates {
        let pred = PredId::new(p);
        if p != model.abox.type_predicate && property.datatype == Datatype::Node {
            request.edge_predicates.push(pred);
            request.ontology_predicates.push(pred);
        }
    }
    request.passage_predicates = model
        .anchors
        .iter()
        .filter(|a| matches!(a.kind, AnchorKind::FullText))
        .map(|a| PredId::new(a.predicate))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let graph = ctx.retrieve(&request).await?;
    let ranking = graph.ppr(Default::default())?;
    let tree = graph.pcst_wire(
        node(string(args, "root")?)?,
        &ranking,
        args["budget_tokens"]
            .as_u64()
            .ok_or_else(|| invalid("budget_tokens", "expected integer"))? as usize,
        args["include_proofs"].as_bool().unwrap_or(true),
    )?;
    Ok(
        json!({"context_id":id,"status":format!("{:?}",tree.status),"tokens":tree.tokens,"tokenizer":TOKENIZER,"context_ndjson":tree.text}),
    )
}

pub(super) async fn invoke(
    host: &OntoBase,
    state: &mut Decision,
    args: &Value,
    cancel: &CallCancel,
) -> Result<Value> {
    let name = string(args, "action")?;
    let key = string(args, "idempotency_key")?;
    let action = state
        .ctx
        .model()
        .actions
        .iter()
        .find(|a| a.name == name)
        .ok_or(Error::PermissionDenied)?;
    let wire = action
        .wire
        .as_ref()
        .filter(|_| action.module_digest.is_some())
        .ok_or(Error::Unsupported {
            operation: "catalog wire binding",
        })?;
    let params = args["args"]
        .as_object()
        .ok_or_else(|| invalid("args", "expected object"))?;
    if wire.fields.len() != params.len() {
        return Err(invalid("args", "fields do not match pinned action"));
    }
    let mut input = node(string(args, "focus")?)?.to_be_bytes().to_vec();
    for field in &wire.fields {
        let raw = params
            .get(&field.name)
            .ok_or_else(|| invalid("args", "missing declared field"))?;
        // Ordinary JSON scalars are interpreted exclusively by the pinned catalog.
        if field.datatype == Datatype::Utf8 {
            let text = raw
                .as_str()
                .ok_or_else(|| invalid("args", "expected UTF-8"))?;
            let len = u32::try_from(text.len()).map_err(|_| invalid("args", "text too long"))?;
            input.extend(len.to_be_bytes());
            input.extend(text.as_bytes());
        } else {
            let tag = match field.datatype {
                Datatype::Node => "node",
                Datatype::Int64 => "i64",
                Datatype::TimestampNs => "timestamp_ns",
                Datatype::Bool => "bool",
                Datatype::Float64 => "f64",
                Datatype::Decimal128 { .. } => "decimal",
                Datatype::Utf8 => return Err(invalid("args", "unexpected text binding")),
            };
            let tagged = Value::Object(Map::from_iter([(tag.to_string(), raw.clone())]));
            let value = crate::wire::decode_value(
                &tagged,
                &field.datatype,
                host.storage(),
                &state.ctx.context().snapshot.branch,
                crate::wire::TextMode::Read,
            )
            .await?;
            input.extend(value.as_bytes());
        }
        if input.len() > 65536 {
            return Err(invalid("args", "encoded arguments exceed budget"));
        }
    }
    let mut hash = blake3::Hasher::new();
    hash.update(&(name.len() as u64).to_be_bytes());
    hash.update(name.as_bytes());
    hash.update(&input);
    let hash = *hash.finalize().as_bytes();
    match &state.dispatch {
        Some((k, h)) if k != key || h != &hash => return Err(Error::IdempotencyConflict),
        _ => {}
    }
    cancel.control.check()?;
    state.dispatch = Some((key.to_owned(), hash));
    match state
        .ctx
        .invoke_controlled(
            name.into(),
            key.into(),
            input.into(),
            cancel.control.clone(),
        )
        .await?
    {
        ActionOutcome::Completed(receipt) => {
            Ok(json!({"status":"completed","receipt_b64":STANDARD.encode(&receipt)}))
        }
        ActionOutcome::ApprovalRequired => Ok(json!({"status":"hitl_approval_required"})),
        _ => Err(Error::Unsupported {
            operation: "action outcome",
        }),
    }
}
