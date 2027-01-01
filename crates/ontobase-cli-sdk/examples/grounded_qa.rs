//! Offline benchmark adapter. Input contains corpus writes and query vectors, never gold labels.
#![forbid(unsafe_code)]

use ontobase_cli_sdk::{Embedded, InputChange, mcp::CallCancel};
use ontobase_id::Value as Scalar;
use ontobase_metamodel::OntologyDefinition;
use ontobase_query::retrieval::{RetrievalRequest, count_tokens};
use ontobase_segment::{graph::GraphBudget, search::SnapshotSearch};
use ontobase_traits::{CommitEpoch, FactKind, NodeId, PredId, SchemaEpoch, TenantId, TimestampNs};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const BODY: u32 = 3;
const EDGE: u32 = 2;
const DENSE: u32 = 4;
const MODEL: u32 = 1;

#[derive(Deserialize)]
struct Question {
    id: String,
    valid_at_ns: i64,
    embedding: Vec<f32>,
    context_limit: usize,
    #[serde(default)]
    privileged_control: bool,
}

#[derive(Deserialize)]
struct Corpus {
    model: OntologyDefinition,
    changes: Vec<InputChange>,
    questions: Vec<Question>,
}

fn number(node: NodeId) -> u64 {
    u64::from_be_bytes(node.to_be_bytes())
}

// Baselines pay for the same passage, predicate, witness and framing as the native
// PCST serializer. Fetch the literal only after the session has authorized its row.
async fn record(
    db: &Embedded,
    session: &ontobase_query::QuerySession,
    node: NodeId,
) -> Result<String> {
    let host = db.host();
    let mut passages = Vec::new();
    for alias in session.alias_facts(node).await? {
        let row = alias.fact;
        if row.predicate.get() != BODY {
            continue;
        }
        if row.handle.kind != FactKind::Stated || !alias.path.is_empty() {
            return Err("fixture expects direct Stated passage evidence".into());
        }
        let text = match row.object.decode(None)? {
            Scalar::ShortStr(text) => text.to_owned(),
            Scalar::DictRef(id) => host.storage().resolve_text(db.branch(), id).await?,
            _ => return Err("passage must be text".into()),
        };
        passages.push(json!({"passage":text,"predicate":BODY,"proof":{
            "stated":u64::from_be_bytes(row.handle.id.to_be_bytes()),"trust":row.handle.trust as u8
        }}));
    }
    if passages.len() != 1 {
        return Err("visible vector must resolve to exactly one visible passage".into());
    }
    Ok(json!({"node":number(node),"passages":passages,"seed_evidence":[]}).to_string() + "\n")
}

async fn evaluate(db: &Embedded, commit: CommitEpoch, q: Question) -> Result<Value> {
    let mut ctx = db
        .context(
            "reader",
            "public",
            Some(commit),
            Some(TimestampNs(q.valid_at_ns)),
        )
        .await?;
    if q.privileged_control {
        ctx.policy_tags.insert("sealed".into());
    }
    let host = db.host();
    let session = db.session(ctx.clone()).await?;
    let search = SnapshotSearch::open_with_analyzers(
        host.storage(),
        host.catalog(),
        host.security(),
        &ctx,
        GraphBudget {
            max_segments: 8,
            max_nodes: 4096,
            max_edges: 16384,
        },
        host.text_analyzers().clone(),
    )
    .await?;
    let ranked = search.grounded_vectors(PredId::new(DENSE), MODEL, &q.embedding, 8 << 20)?;
    if q.privileged_control {
        let ranking: Vec<_> = ranked.iter().map(|hit| number(hit.fact.subject)).collect();
        return Ok(json!({"id":q.id,"rank":ranking}));
    }
    let first = ranked
        .first()
        .ok_or("fixture has no visible vector")?
        .fact
        .subject;
    let mut records = BTreeMap::new();
    let mut ranking = Vec::new();
    for hit in &ranked {
        let node = hit.fact.subject;
        let key = number(node);
        records.insert(key, record(db, &session, node).await?);
        ranking.push(key);
    }
    let req = RetrievalRequest {
        // Two graph comparators get the same first three vector seeds and root.
        seeds: ranked
            .iter()
            .take(3)
            .enumerate()
            .map(|(i, h)| (h.fact.subject, 1.0 / (i + 1) as f64))
            .collect(),
        edge_predicates: vec![PredId::new(EDGE)],
        passage_predicates: vec![PredId::new(BODY)],
        ..Default::default()
    };
    let graph = session.retrieve(&req).await?;
    let edges: Vec<_> = graph.explanations().collect();
    let ppr = graph.ppr(Default::default())?;
    let scores: Vec<_> = ppr
        .scores()
        .iter()
        .map(|(n, s)| (number(*n), s.to_bits()))
        .collect();
    let distances: Vec<_> = ranked.iter().map(|hit| hit.score.to_bits()).collect();
    let tree = graph.pcst(first, &ppr, q.context_limit)?;
    if tree.tokens != count_tokens(&tree.text) || tree.tokens > q.context_limit {
        return Err("native tree token accounting".into());
    }
    Ok(
        json!({"id":q.id,"commit":commit.0,"valid_at_ns":q.valid_at_ns,
        "rank":ranking,"distance_bits":distances,"ppr_bits":scores,"records":records,"edges":edges,
        "status":format!("{:?}",tree.status),"pcst":tree.text}),
    )
}

async fn run() -> Result<()> {
    let corpus: Corpus = serde_json::from_reader(io::stdin().lock())?;
    let folder = tempfile::tempdir()?;
    let db = Embedded::open(folder.path(), TenantId(1), "main").await?;
    let base = db.define_schema(&corpus.model, SchemaEpoch(0)).await?;
    let commit = db
        .write_inputs(corpus.changes, "public", Some(base), &CallCancel::default())
        .await?;
    db.wait(commit, std::time::Duration::from_secs(30)).await?;
    for q in corpus.questions {
        println!("{}", evaluate(&db, commit, q).await?);
    }
    Ok(())
}

fn main() -> Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run())
}
