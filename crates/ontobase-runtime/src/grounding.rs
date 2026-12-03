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

pub async fn ground_entities(
    host: &OntoBase,
    ctx: &mut ActionContext<'_>,
    query: &GroundQuery,
    concepts: &[u64],
    top_k: usize,
) -> Result<Vec<GroundHit>> {
    if top_k == 0
        || top_k > 128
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
    let requested = query.dense.as_ref().map(|(p, m, _)| (p.get(), m.as_str()));
    let vectors = query
        .dense
        .as_ref()
        .map(|(_, _, v)| v.as_slice())
        .unwrap_or_default();
    if !vectors.iter().all(|v| v.is_finite()) {
        return Err(invalid("dense", "nonfinite f32"));
    }
    let mut dense_found = false;
    let mut rankings = Vec::<(u64, Vec<SearchHit>)>::new();
    for anchor in &model.anchors {
        let p = PredId::new(anchor.predicate);
        let rows = match anchor.kind {
            AnchorKind::FullText => {
                if let Some(text) = query.text.as_deref() {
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
                    search.grounded_vectors(p, model_id(anchor)?, vectors, 8 << 20)?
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
