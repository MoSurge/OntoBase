//! The bounded graph-pattern subset shared by SQL/PGQ and GQL.
//! Node property projections resolve a catalog-declared single-valued predicate.
//! An edge projects its witness FactId. Its PropsRef extension slots have opaque
//! per-field bytes in the storage contract, so typed edge-property expressions
//! return `UnsupportedFeature` at binding time.
use ontobase_metamodel::OntologyDefinition;
use ontobase_query::{QuerySession, join::JoinOptions};
use ontobase_runtime::OntoBase;
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, time::Instant};

mod bind;
mod parser;
mod run;
mod scalar;
pub mod sparql;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Dialect {
    Pgq,
    Gql,
}

impl Dialect {
    pub fn parse(name: &str) -> Result<Self> {
        if name.eq_ignore_ascii_case("pgq") || name.eq_ignore_ascii_case("sql/pgq") {
            Ok(Self::Pgq)
        } else if name.eq_ignore_ascii_case("gql") {
            Ok(Self::Gql)
        } else {
            Err(LanguageError {
                category: "UnsupportedDialect",
                dialect: None,
                span: None,
                feature: None,
                message: "supported dialects are pgq and gql".into(),
            })
        }
    }
}

/// Half-open byte offsets within the original UTF-8 request.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}
impl Span {
    fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
}

#[derive(Debug, Serialize, thiserror::Error)]
#[error("{category}: {message}")]
pub struct LanguageError {
    #[serde(rename = "code")]
    category: &'static str,
    pub dialect: Option<Dialect>,
    pub span: Option<Span>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feature: Option<String>,
    pub message: String,
}
impl LanguageError {
    pub fn code(&self) -> &'static str {
        self.category
    }
    fn new(d: Dialect, code: &'static str, span: Option<Span>, msg: impl Into<String>) -> Self {
        let message = msg.into();
        Self {
            category: code,
            dialect: Some(d),
            span,
            feature: (code == "UnsupportedFeature").then(|| message.clone()),
            message,
        }
    }
    fn unsupported(d: Dialect, s: Span, f: &str) -> Self {
        Self::new(d, "UnsupportedFeature", Some(s), f)
    }
    fn syntax(d: Dialect, s: Span, e: &str) -> Self {
        Self::new(d, "SyntaxError", Some(s), format!("expected {e}"))
    }
    fn binding(d: Dialect, s: Span, e: &str) -> Self {
        Self::new(d, "BindingError", Some(s), e)
    }
    fn typed(d: Dialect, s: Span, e: &str) -> Self {
        Self::new(d, "TypeError", Some(s), e)
    }
    fn budget(d: Dialect, e: &str) -> Self {
        Self::new(d, "BudgetExceeded", None, e)
    }
    fn timeout(d: Dialect) -> Self {
        Self::new(d, "Timeout", None, "query deadline exceeded")
    }
    fn internal(d: Dialect) -> Self {
        Self::new(
            d,
            "ExecutionError",
            None,
            "invalid result from execution backend",
        )
    }
    fn backend(d: Dialect, e: &(dyn std::error::Error + 'static)) -> Self {
        let mut cause = Some(e);
        while let Some(err) = cause {
            if err.is::<ontobase_query::join::JoinBudgetExceeded>() {
                return Self::budget(d, "graph execution");
            }
            if let Some(err) = err.downcast_ref::<ontobase_traits::Error>() {
                use ontobase_traits::Error;
                match err {
                    Error::PermissionDenied => {
                        return Self::new(d, "PermissionDenied", None, "permission denied");
                    }
                    Error::Unsupported { operation } => {
                        return Self::new(d, "UnsupportedFeature", None, *operation);
                    }
                    Error::ReasoningBudget { resource, .. } => return Self::budget(d, resource),
                    Error::Timeout { .. } => return Self::timeout(d),
                    Error::Cancelled { .. } => {
                        return Self::new(d, "Cancelled", None, "query cancelled");
                    }
                    _ => {}
                }
            }
            cause = err.source();
        }
        Self::new(d, "ExecutionError", None, "query execution failed")
    }
}
pub type Result<T> = std::result::Result<T, LanguageError>;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Witness {
    pub fact_id: String,
    pub kind: &'static str,
}
#[derive(Debug, PartialEq, Serialize)]
pub struct QueryRow {
    pub values: Vec<Value>,
    pub witnesses: Vec<Witness>,
    pub valid_start_ns: String,
    pub valid_end_ns: Option<String>,
    pub trust: &'static str,
}
#[derive(Debug, PartialEq, Serialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<QueryRow>,
}

pub(crate) struct ParsedQuery<'a> {
    dialect: Dialect,
    statement: parser::Statement<'a>,
}

pub(crate) fn parse(dialect: Dialect, source: &str) -> Result<ParsedQuery<'_>> {
    Ok(ParsedQuery {
        dialect,
        statement: parser::parse(dialect, source)?,
    })
}

/// Execute on a session opened by the same host. All data reads flow through the
/// session's authorized ontology relation, including optional scalar properties.
pub async fn execute(
    host: &OntoBase,
    session: &QuerySession,
    dialect: Dialect,
    source: &str,
    params: &BTreeMap<String, Value>,
    options: JoinOptions,
) -> Result<QueryResult> {
    execute_parsed(host, session, parse(dialect, source)?, params, options).await
}

pub(crate) async fn execute_parsed(
    host: &OntoBase,
    session: &QuerySession,
    query: ParsedQuery<'_>,
    params: &BTreeMap<String, Value>,
    options: JoinOptions,
) -> Result<QueryResult> {
    let dialect = query.dialect;
    let start = Instant::now();
    let timeout = options.timeout;
    let work = async {
        // Query parameters are scalars. Bound their retained size before the
        // binder copies text from an embedded caller or a network request.
        let parameter_bytes = params.iter().try_fold(0usize, |sum, (name, v)| {
            let size = name.len().saturating_add(v.as_str().map_or(48, str::len));
            sum.checked_add(size)
        });
        if parameter_bytes.is_none_or(|n| n > options.max_bytes / 8) {
            return Err(LanguageError::budget(dialect, "parameter bytes"));
        }
        let schema = session.schema_epoch();
        let bytes = host
            .catalog()
            .read_ontology(session.context().snapshot.branch.tenant, schema)
            .await
            .map_err(|e| LanguageError::backend(dialect, &e))?
            .ok_or_else(|| {
                LanguageError::new(
                    dialect,
                    "BindingError",
                    None,
                    "pinned ontology is unavailable",
                )
            })?;
        if bytes.len() > options.max_bytes / 8 {
            return Err(LanguageError::budget(dialect, "catalog bytes"));
        }
        let model =
            OntologyDefinition::from_bytes(&bytes).map_err(|_| LanguageError::internal(dialect))?;
        if model.epoch != schema.0 {
            return Err(LanguageError::internal(dialect));
        }
        let plan = bind::compile(dialect, &query.statement, &model, params)?;
        run::execute(host, session, dialect, plan, options, start).await
    };
    tokio::time::timeout(timeout, work)
        .await
        .map_err(|_| LanguageError::timeout(dialect))?
}
