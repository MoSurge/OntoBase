//! Bounded, read-only SPARQL on the authorized OntoBase relation.
use crate::rdf::Term;
use serde::Serialize;
use std::collections::BTreeMap;

mod evaluate;
mod lex;
mod parser;
#[cfg(test)]
mod tests;
pub use parser::parse;

#[derive(Debug, thiserror::Error, Serialize)]
#[error("{code} at {line}:{column}: {feature}")]
pub struct Diagnostic {
    pub dialect: &'static str,
    pub code: &'static str,
    pub feature: String,
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub column: usize,
}
impl Diagnostic {
    fn at(src: &str, start: usize, end: usize, code: &'static str, feature: &str) -> Self {
        let prefix = src.get(..start).unwrap_or("");
        let mut lines = 1;
        let mut column = 1;
        let mut cr = false;
        for c in prefix.chars() {
            match c {
                '\r' => {
                    lines += 1;
                    column = 1;
                }
                '\n' => {
                    if !cr {
                        lines += 1;
                    }
                    column = 1;
                }
                _ => column += 1,
            }
            cr = c == '\r';
        }
        Self {
            dialect: "sparql",
            code,
            feature: feature.into(),
            start,
            end,
            line: lines,
            column,
        }
    }
    pub(crate) fn execution(code: &'static str, feature: &str) -> Self {
        Self::at("", 0, 0, code, feature)
    }
}
pub type Result<T> = std::result::Result<T, Diagnostic>;

#[derive(Clone, Debug)]
enum Slot {
    Var(String),
    Constant(Term),
}

#[derive(Clone, Debug)]
struct Step {
    pred: Slot,
    inverse: bool,
}
#[derive(Clone, Debug)]
enum Path {
    Edge(Step),
    Sequence(Step, Step),
    Repeat(Step, u8, u8),
}
#[derive(Clone, Debug)]
struct Pattern {
    s: Slot,
    p: Path,
    o: Slot,
}

#[derive(Debug)]
enum Expr {
    Slot(Slot),
    Call(String, Box<Expr>),
    Not(Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Regex(Box<Expr>, regex::Regex, usize, bool),
}

#[derive(Debug)]
enum Operation {
    Pattern(Pattern),
    Optional(Group),
    Alternatives(Vec<Group>),
}
#[derive(Default, Debug)]
struct Group {
    ops: Vec<Operation>,
    filters: Vec<Expr>,
}

#[derive(Debug)]
enum Form {
    Select {
        fields: Option<Vec<String>>,
        distinct: bool,
    },
    Ask,
    Construct(Vec<Pattern>),
}

#[derive(Debug)]
pub struct Query {
    form: Form,
    body: Group,
    order: Vec<(String, bool)>,
    offset: usize,
    limit: Option<usize>,
}

impl Query {
    pub(crate) fn max_path_depth(&self) -> usize {
        fn group_depth(group: &Group) -> usize {
            group
                .ops
                .iter()
                .map(|op| match op {
                    Operation::Pattern(pattern) => match pattern.p {
                        Path::Edge(_) => 1,
                        Path::Sequence(_, _) => 2,
                        Path::Repeat(_, _, high) => usize::from(high),
                    },
                    Operation::Optional(group) => group_depth(group),
                    Operation::Alternatives(arms) => {
                        arms.iter().map(group_depth).max().unwrap_or(0)
                    }
                })
                .max()
                .unwrap_or(0)
        }
        group_depth(&self.body)
    }
}

impl Query {
    pub(crate) fn positive_point_existence(&self) -> bool {
        matches!(self.form, Form::Ask)
            && self.offset == 0
            && self.limit.is_none()
            && self.order.is_empty()
            && self.body.filters.is_empty()
            && !self.body.ops.is_empty()
            && self
                .body
                .ops
                .iter()
                .all(|op| matches!(op, Operation::Pattern(_)))
    }
}

/// A projected triple and one already authorized temporal witness.
/// Only the session adapter constructs these rows.
#[derive(Clone)]
pub(crate) struct Visible {
    pub triple: crate::rdf::Triple,
    pub interval: ontobase_traits::ValidInterval,
    pub trust: ontobase_traits::TrustTier,
    pub witnesses: Vec<super::Witness>,
}
type Bindings = BTreeMap<String, Term>;
#[cfg(test)]
pub(crate) use evaluate::evaluate;
pub(crate) use evaluate::{IndexedRdfGraph, evaluate_indexed};
