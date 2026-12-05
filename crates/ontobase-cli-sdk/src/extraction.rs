//! Snapshot-bound extraction protocol shared by the CLI, Python and MCP.
use crate::{invalid, wire};
use ontobase_metamodel::{OntologyDefinition, extraction::GrammarFormat};
use ontobase_runtime::OntoBase;
use ontobase_runtime::extraction::{ExtractionDisposition, ExtractionRequest};
use ontobase_traits::*;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub class: String,
    pub passage: String,
    pub body_fact: String,
    /// Preserve the raw JSON so repeated members reach the typed decoder.
    pub document: String,
    pub query: String,
    #[serde(default)]
    pub vector: Option<Vec<f32>>,
    pub idempotency_key: String,
}

pub async fn submit(
    host: &OntoBase,
    ctx: &AuthContext,
    input: Input,
    control: ActionControl,
) -> Result<Value> {
    let NodeId::Concept(class) = wire::node(&input.class)? else {
        return Err(invalid("class", "expected a ConceptId"));
    };
    let NodeId::Fact(body_fact) = wire::node(&input.body_fact)? else {
        return Err(invalid("body_fact", "expected a FactId"));
    };
    let req = ExtractionRequest {
        target_class: u64::from_be_bytes(class.to_be_bytes()),
        passage: wire::node(&input.passage)?,
        body_fact,
        document: input.document.into_bytes(),
        query: input.query,
        vector: input.vector,
        idempotency_key: input.idempotency_key,
    };
    let outcome = host.extract_configured(ctx, req, control).await?;
    Ok(
        json!({"commit":outcome.commit.0.to_string(),"subject":wire::node_hex(outcome.subject),"disposition":match outcome.disposition {
            ExtractionDisposition::Created=>"created", ExtractionDisposition::Merged=>"merged",
            ExtractionDisposition::Pending=>"pending", ExtractionDisposition::Conflict=>"conflict",
        }}),
    )
}

pub async fn grammar(
    host: &OntoBase,
    ctx: &AuthContext,
    class: &str,
    dialect: &str,
) -> Result<Value> {
    let NodeId::Concept(id) = wire::node(class)? else {
        return Err(invalid("class", "expected a ConceptId"));
    };
    host.security().authorize_grammar(ctx, id).await?;
    let snap = host
        .catalog()
        .read_manifest(&ctx.snapshot.branch, Some(ctx.snapshot.commit))
        .await?;
    if snap.branch != ctx.snapshot.branch || snap.commit != ctx.snapshot.commit {
        return Err(Error::PermissionDenied);
    }
    let format = match dialect {
        "llguidance" => GrammarFormat::LLGuidance,
        "xgrammar" => GrammarFormat::XGrammar,
        "json-schema" => GrammarFormat::JsonSchema,
        _ => {
            return Err(invalid(
                "format",
                "expected llguidance, xgrammar or json-schema",
            ));
        }
    };
    let bytes = host
        .catalog()
        .read_ontology(snap.branch.tenant, snap.schema)
        .await?
        .ok_or(Error::PermissionDenied)?;
    if bytes.len() > 8 << 20 {
        return Err(invalid("schema", "projection budget exceeded"));
    }
    let model = OntologyDefinition::from_bytes(&bytes)
        .map_err(|_| invalid("schema", "invalid pinned ontology"))?;
    if model.epoch != snap.schema.0 {
        return Err(Error::PermissionDenied);
    }
    let class_id = u64::from_be_bytes(id.to_be_bytes());
    let compiled = model
        .compile(Default::default())
        .map_err(|_| invalid("schema", "invalid pinned ontology"))?;
    let grammar = compiled
        .export_extraction_grammar(&[class_id], format)
        .map_err(|e| invalid("grammar", e.to_string()))?;
    if grammar.len() > 512 << 10 {
        return Err(invalid("grammar", "projection budget exceeded"));
    }
    Ok(
        json!({"dialect":dialect,"schema":snap.schema.0.to_string(),"digest":blake3::hash(grammar.as_bytes()).to_hex().as_str(),"grammar":grammar}),
    )
}
