//! Authorized hybrid retrieval and reciprocal rank fusion shared by MCP and extraction.
use crate::{ActionContext, OntoBase};
use ontobase_metamodel::{AnchorKind, MultimodalAnchor};
use ontobase_segment::{
    graph::GraphBudget,
    search::{SearchHit, SnapshotSearch},
};
use ontobase_traits::*;
use std::collections::{BTreeMap, BTreeSet};

const GRAPH: GraphBudget = GraphBudget {
    max_segments: 8,
    max_nodes: 16384,
    max_edges: 65536,
};
fn invalid(field: &'static str, reason: &'static str) -> Error {
    Error::InvalidInput {
        field,
        reason: reason.into(),
    }
}
pub struct GroundQuery {
    pub text: Option<String>,
    pub dense: Option<(PredId, String, Vec<f32>)>,
}
/// An explicitly requested catalog model. Metric, precision and physical ID
/// are resolved by the host from the pinned schema.
pub struct GroundSlot {
    pub predicate: PredId,
    pub model: String,
    pub value: media_v2::FieldValue,
}
pub struct GroundHit {
    pub entity: NodeId,
    pub score: f64,
    pub concepts: Vec<u64>,
    pub evidence: Vec<FactHandle>,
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
    concepts: BTreeSet<u64>,
    proof: BTreeMap<FactId, FactHandle>,
}

struct TypeEvidence {
    class: u64,
    handle: FactHandle,
    path: Vec<FactHandle>,
}

/// Resolve each subject once across modalities. Keep only the authorized type
/// witnesses and charge equality paths against the shared graph budget.
#[derive(Default)]
struct TypeCache {
    rows: BTreeMap<NodeId, Vec<TypeEvidence>>,
    work: usize,
}

impl TypeCache {
    async fn get(
        &mut self,
        ctx: &mut ActionContext<'_>,
        subject: NodeId,
        type_predicate: u32,
    ) -> Result<&[TypeEvidence]> {
        if self.rows.len() >= GRAPH.max_nodes && !self.rows.contains_key(&subject) {
            return Err(invalid("grounding", "type lookup node budget exceeded"));
        }
        let entry = match self.rows.entry(subject) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let mut types = Vec::new();
                for row in ctx.alias_facts(subject).await? {
                    self.work = self.work.saturating_add(1 + row.path.len());
                    if self.work > GRAPH.max_edges {
                        return Err(invalid("grounding", "type evidence budget exceeded"));
                    }
                    if row.fact.predicate.get() == type_predicate
                        && let Ok(ontobase_id::Value::Node(NodeId::Concept(id))) =
                            row.fact.object.decode(None)
                    {
                        types.push(TypeEvidence {
                            class: u64::from_be_bytes(id.to_be_bytes()),
                            handle: row.fact.handle,
                            path: row.path,
                        });
                    }
                }
                entry.insert(types)
            }
        };
        Ok(entry.as_slice())
    }
}

fn triple(f: &FactRecord) -> ReasoningTriple {
    ReasoningTriple {
        subject: f.subject,
        predicate: f.predicate,
        object: f.object,
    }
}

pub async fn ground_entities(
    host: &OntoBase,
    ctx: &mut ActionContext<'_>,
    query: &GroundQuery,
    concepts: &[u64],
    top_k: usize,
) -> Result<Vec<GroundHit>> {
    ground_entities_with_slots(host, ctx, query, &[], concepts, top_k).await
}

pub async fn ground_entities_with_slots(
    host: &OntoBase,
    ctx: &mut ActionContext<'_>,
    query: &GroundQuery,
    slots: &[GroundSlot],
    concepts: &[u64],
    top_k: usize,
) -> Result<Vec<GroundHit>> {
    if top_k == 0
        || top_k > 128
        || slots.len() > 8
        || query.text.as_ref().is_some_and(|s| s.len() > 65536)
        || query
            .dense
            .as_ref()
            .is_some_and(|(_, _, v)| v.len() > 65536)
    {
        return Err(invalid("grounding", "query exceeds budget"));
    }
    let model = ctx.model().clone();
    let compiled = model
        .compile(Default::default())
        .map_err(|_| invalid("schema", "invalid pinned ontology"))?;
    if !concepts.iter().all(|c| model.tbox.classes.contains_key(c)) {
        return Err(invalid("concept", "unknown catalog class"));
    }
    let requested = query.dense.as_ref().map(|(p, m, _)| (p.get(), m.as_str()));
    let vectors = query
        .dense
        .as_ref()
        .map(|(_, _, v)| v.as_slice())
        .unwrap_or_default();
    if !vectors.iter().all(|v| v.is_finite()) {
        return Err(invalid("dense", "nonfinite f32"));
    }
    use media_v2::{FieldValue, Modality};
    let mut selected = BTreeSet::new();
    for anchor in &model.anchors {
        let modality = match anchor.kind {
            AnchorKind::FullText if query.text.is_some() => Modality::Text,
            AnchorKind::Dense { .. }
                if requested == Some((anchor.predicate, anchor.model.as_str())) =>
            {
                Modality::Dense
            }
            _ => continue,
        };
        selected.insert((PredId::new(anchor.predicate), model_id(anchor)?, modality));
    }
    let mut bindings = Vec::with_capacity(slots.len());
    for input in slots {
        let modality = match input.value {
            FieldValue::Dense(_) => Modality::Dense,
            FieldValue::Binary(_) => Modality::Binary,
            FieldValue::MultiVector(_) => Modality::MultiVector,
            _ => return Err(invalid("vector slot", "unsupported query modality")),
        };
        let mut bound = None;
        for anchor in &model.vector_slots {
            if anchor.predicate == input.predicate.get() && anchor.model == input.model {
                let format = anchor
                    .format
                    .physical()
                    .map_err(|_| invalid("schema", "invalid vector slot definition"))?;
                if format.modality() == modality {
                    bound = Some((anchor, format));
                    break;
                }
            }
        }
        let (anchor, format) =
            bound.ok_or_else(|| invalid("vector slot", "no matching catalog binding"))?;
        if !selected.insert((input.predicate, anchor.physical_model_id, modality)) {
            return Err(invalid("vector slot", "duplicate requested slot"));
        }
        bindings.push((input, anchor, format));
    }
    let mut search = SnapshotSearch::open_with_analyzers(
        host.storage(),
        host.catalog(),
        host.security(),
        ctx.context(),
        GRAPH,
        host.text_analyzers().clone(),
    )
    .await?;
    // A backend may supply inferred media. Verify its authorized roots before
    // its geometry or text contributes to any score, including corpus statistics.
    let mut inferred = BTreeSet::new();
    search.restrict_media(|predicate, model, modality, f| {
        if !selected.contains(&(predicate, model, modality)) {
            return false;
        }
        if f.handle.kind == FactKind::Inferred {
            inferred.insert((f.handle.id, triple(f)));
        }
        true
    });
    let roots = ctx.media_proofs(&inferred, GRAPH.max_edges).await?;
    search.restrict_fields(|f| {
        f.handle.kind == FactKind::Stated || roots.contains_key(&(f.handle.id, triple(f)))
    });
    let mut dense_found = false;
    let mut remaining = 8 << 20;
    let mut rankings = Vec::<(u64, Vec<SearchHit>)>::new();
    for anchor in &model.anchors {
        let p = PredId::new(anchor.predicate);
        let rows = match anchor.kind {
            AnchorKind::FullText => {
                if let Some(text) = query.text.as_deref() {
                    let physical = model_id(anchor)?;
                    ctx.include_evidence(search.text_corpus_trust(p, physical));
                    search.text_for_slot(p, physical, text, GRAPH.max_edges)?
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
                    search.grounded_legacy(p, model_id(anchor)?, vectors, &mut remaining)?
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
    // Encoding hot token sets includes rotations and the per-token SimHash and
    // projection work. This ceiling is shared by every selected vector slot.
    let mut types = TypeCache::default();
    let mut slot_work = 64 << 20;
    let mut rows_used = rankings.iter().map(|(_, hits)| hits.len()).sum::<usize>();
    for (input, anchor, format) in bindings {
        let modality = format.modality();
        // Filter requested classes before applying the candidate cap. An
        // unrelated class must not displace an eligible entity from Top-k.
        let mut subjects = BTreeSet::new();
        search.restrict_slot(
            input.predicate,
            anchor.physical_model_id,
            modality,
            |fact| {
                subjects.insert(fact.subject);
                true
            },
        );
        let mut eligible = BTreeSet::new();
        for subject in subjects {
            if !matches!(subject, NodeId::Entity(_)) {
                continue;
            }
            let evidence = types.get(ctx, subject, model.abox.type_predicate).await?;
            if evidence.iter().any(|row| {
                compiled.classes().is_subtype(row.class, anchor.owner_class)
                    && (concepts.is_empty()
                        || concepts
                            .iter()
                            .any(|p| compiled.classes().is_subtype(row.class, *p)))
            }) {
                eligible.insert(subject);
            }
        }
        search.restrict_slot(input.predicate, anchor.physical_model_id, modality, |f| {
            eligible.contains(&f.subject)
        });
        let rows = search
            .grounded_slot(
                host.storage(),
                input.predicate,
                anchor.physical_model_id,
                format,
                &input.value,
                &mut slot_work,
            )
            .await?;
        let (digest, trust) =
            search.slot_evidence(input.predicate, anchor.physical_model_id, modality);
        ctx.include_evidence(trust);
        ctx.bind_evidence(&digest);
        rows_used = rows_used.saturating_add(rows.len());
        if rows_used > GRAPH.max_edges {
            return Err(invalid("grounding", "candidate budget exceeded"));
        }
        rankings.push((anchor.owner_class, rows));
    }
    let mut result = BTreeMap::<NodeId, Hit>::new();
    for (owner, rows) in rankings {
        // Each eligible entity contributes once per ranking, even when several
        // authorized intervals for the same slot overlap at the pinned time.
        let mut ranked = BTreeSet::new();
        for hit in rows {
            ctx.include_evidence(hit.fact.handle.trust);
            ctx.bind_evidence(&hit.fact.handle.id.to_be_bytes());
            let subject = hit.fact.subject;
            if !matches!(subject, NodeId::Entity(_)) {
                continue;
            }
            let mut proof = BTreeMap::new();
            let mut add = |h: &FactHandle| {
                proof.insert(h.id, h.clone());
            };
            add(&hit.fact.handle);
            if let Some(leaves) = roots.get(&(hit.fact.handle.id, triple(&hit.fact))) {
                for h in leaves {
                    add(h);
                }
            }
            let mut classes = BTreeSet::new();
            for row in types.get(ctx, subject, model.abox.type_predicate).await? {
                if compiled.classes().is_subtype(row.class, owner) {
                    classes.insert(row.class);
                    add(&row.handle);
                    for link in &row.path {
                        add(link);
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
            if ranked.insert(subject) {
                item.score += 1.0 / (60.0 + ranked.len() as f64);
            }
            item.concepts.extend(classes);
            item.proof.extend(proof);
        }
    }
    let mut results: Vec<_> = result.into_iter().collect();
    results.sort_by(|(a, x), (b, y)| y.score.total_cmp(&x.score).then(a.cmp(b)));
    Ok(results
        .into_iter()
        .take(top_k)
        .map(|(entity, h)| GroundHit {
            entity,
            score: h.score,
            concepts: h.concepts.into_iter().collect(),
            evidence: h.proof.into_values().collect(),
        })
        .collect())
}
