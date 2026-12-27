//! RDF interchange and SPARQL bind to the same pinned ontology and security context.
use crate::{
    Embedded,
    language::sparql::Diagnostic,
    rdf::{self, Format, Span, Term, Triple, profile::Metadata},
};
use ontobase_metamodel::{Datatype, OntologyDefinition};
use ontobase_traits::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

mod import;
mod read;
pub use import::import_rdf;
pub use read::{
    SparqlExecutionOptions, export_rdf, export_rdf_bounded, export_rdf_bounded_with_view,
    export_rdf_on_host_with_view, export_rdf_with_view, sparql, sparql_bounded,
    sparql_bounded_with_view, sparql_on_host, sparql_on_host_with_options, sparql_with_options,
    sparql_with_view,
};

#[derive(Debug, thiserror::Error)]
pub enum InteropError {
    #[error(transparent)]
    Engine(#[from] Error),
    #[error(transparent)]
    Rdf(#[from] rdf::RdfError),
    #[error(transparent)]
    Sparql(#[from] Diagnostic),
}
pub type Result<T> = std::result::Result<T, InteropError>;
fn bind_err(at: Span, message: &'static str) -> InteropError {
    rdf::RdfError {
        code: "BindingError",
        message,
        span: at,
    }
    .into()
}

const ORIGIN: Span = Span {
    start: 0,
    end: 0,
    line: 1,
    column: 1,
};

/// The physical scalar may normalize several RDF terms to one value. Keep
/// the exact terms and portable source claim beside the independently owned row.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u8,
    triple: Triple,
    metadata: Option<Metadata>,
}
impl Stored {
    fn load(data: &Bytes) -> Result<Self> {
        let corrupt = || crate::invalid("RDF member", "invalid versioned term encoding");
        if data.len() > rdf::MAX_DOCUMENT {
            return Err(corrupt().into());
        }
        let value: Self = serde_json::from_slice(data).map_err(|_| corrupt())?;
        if value.version != 1 {
            return Err(corrupt().into());
        }
        Ok(value)
    }
    fn encode(&self) -> Result<Bytes> {
        Ok(Bytes::from(serde_json::to_vec(self).map_err(|_| {
            crate::invalid("RDF member", "cannot encode RDF terms")
        })?))
    }
}

struct Model<'a> {
    schema: &'a OntologyDefinition,
    predicates: BTreeMap<String, (PredId, Datatype)>,
    classes: BTreeMap<String, NodeId>,
}
fn catalog_iri(kind: &str, name: &str) -> String {
    use std::fmt::Write;
    if rdf::resolve_iri(name, None).is_ok() {
        return name.to_owned();
    }
    let mut iri = format!("urn:ontobase:schema:v1:{kind}:");
    for byte in name.bytes() {
        let _ = write!(&mut iri, "{byte:02x}");
    }
    iri
}
impl<'a> Model<'a> {
    fn new(schema: &'a OntologyDefinition) -> Result<Self> {
        let mut predicates = BTreeMap::new();
        for (raw, p) in &schema.tbox.predicates {
            let iri = if *raw == schema.abox.type_predicate {
                rdf::RDF_TYPE.to_owned()
            } else {
                catalog_iri("predicate", &p.name)
            };
            if predicates
                .insert(iri, (PredId::new(*raw), p.datatype))
                .is_some()
            {
                return Err(crate::invalid("RDF schema", "ambiguous registered predicate").into());
            }
        }
        if predicates
            .insert(
                rdf::RDF_TYPE.to_owned(),
                (PredId::new(schema.abox.type_predicate), Datatype::Node),
            )
            .is_some_and(|p| p != (PredId::new(schema.abox.type_predicate), Datatype::Node))
        {
            return Err(crate::invalid("RDF schema", "ambiguous type predicate").into());
        }
        let mut classes = BTreeMap::new();
        for (word, name) in &schema.tbox.classes {
            let id = ConceptId::from_be_bytes(word.to_be_bytes())
                .map_err(|_| crate::invalid("RDF schema", "invalid class identity"))?;
            if classes
                .insert(catalog_iri("class", name), NodeId::Concept(id))
                .is_some()
            {
                return Err(crate::invalid("RDF schema", "ambiguous registered class").into());
            }
        }
        Ok(Self {
            schema,
            predicates,
            classes,
        })
    }
    fn property(&self, p: PredId) -> Result<(String, Datatype)> {
        if p.get() == self.schema.abox.type_predicate {
            return Ok((rdf::RDF_TYPE.to_owned(), Datatype::Node));
        }
        let prop = self
            .schema
            .tbox
            .predicates
            .get(&p.get())
            .ok_or_else(|| bind_err(ORIGIN, "visible predicate has no registered IRI"))?;
        Ok((catalog_iri("predicate", &prop.name), prop.datatype))
    }
}
fn budget() -> ReasoningBudget {
    ReasoningBudget {
        max_candidates: 1_000_000,
        max_derived: 65_536,
        max_bytes: 64 << 20,
        ..Default::default()
    }
}

fn sequence(parts: &[&[u8]]) -> u64 {
    let mut h = blake3::Hasher::new_derive_key("OntoBase RDF routed identity v1");
    for part in parts {
        h.update(&(part.len() as u64).to_be_bytes());
        h.update(part);
    }
    let mut word = [0; 8];
    word[3..].copy_from_slice(&h.finalize().as_bytes()[..5]);
    u64::from_be_bytes(word)
}
fn policy_iri(tag: &str) -> String {
    use std::fmt::Write;
    let mut iri = String::from("urn:ontobase:policy:tag:");
    for b in tag.bytes() {
        let _ = write!(&mut iri, "{b:02x}");
    }
    iri
}
fn check_ctx(db: &Embedded, ctx: &AuthContext) -> Result<()> {
    if &ctx.snapshot.branch != db.branch() {
        return Err(Error::PermissionDenied.into());
    }
    Ok(())
}
