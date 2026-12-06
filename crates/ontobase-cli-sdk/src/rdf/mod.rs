//! Offline, bounded RDF exchange profile defined in ADR-022.
mod iri;
mod jsonld;
mod output;
pub mod profile;
mod scalar;
mod turtle;

use std::{
    collections::{BTreeMap, BTreeSet},
    str::FromStr,
};

pub use iri::resolve_iri;
pub use output::canonical_labels;
pub use scalar::{LiteralValue, literal_value, timestamp, timestamp_lexical};

pub const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
pub const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
pub const MAX_DOCUMENT: usize = 8 << 20;
const MAX_TRIPLES: usize = 65_536;
const MAX_BLANKS: usize = 8_192;
const MAX_TERM: usize = 64 << 10;
const MAX_IRI: usize = 4096;
const MAX_MEMORY: usize = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    NTriples,
    Turtle,
    JsonLd,
}

impl FromStr for Format {
    type Err = &'static str;
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "nt" | "n-triples" | "ntriples" => Ok(Self::NTriples),
            "ttl" | "turtle" => Ok(Self::Turtle),
            "jsonld" | "json-ld" => Ok(Self::JsonLd),
            _ => Err("unsupported RDF format"),
        }
    }
}

#[derive(
    Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Term {
    Iri(String),
    Blank(String),
    Literal { lexical: String, datatype: String },
}

impl Term {
    fn bytes(&self) -> usize {
        match self {
            Self::Iri(s) | Self::Blank(s) => s.len(),
            Self::Literal { lexical, datatype } => lexical.len() + datatype.len(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Triple {
    pub subject: Term,
    pub predicate: String,
    pub object: Term,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    pub triple: Triple,
    pub span: Span,
}

#[derive(Debug, Clone, thiserror::Error, serde::Serialize)]
#[error("{code} at {span:?}: {message}")]
pub struct RdfError {
    pub code: &'static str,
    pub message: &'static str,
    pub span: Span,
}

impl Span {
    fn error(self, code: &'static str, message: &'static str) -> RdfError {
        RdfError {
            code,
            message,
            span: self,
        }
    }
    fn syntax(self, message: &'static str) -> RdfError {
        self.error("SyntaxError", message)
    }
    fn limit(self, message: &'static str) -> RdfError {
        self.error("BudgetExceeded", message)
    }
    fn unsupported(self, message: &'static str) -> RdfError {
        self.error("UnsupportedFeature", message)
    }
}

const START: Span = Span {
    start: 0,
    end: 0,
    line: 1,
    column: 1,
};

#[derive(Clone)]
struct Cursor<'a> {
    input: &'a str,
    pos: usize,
    line: usize,
    column: usize,
}

impl<'a> Cursor<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
            pos: 0,
            line: 1,
            column: 1,
        }
    }
    fn rest(&self) -> &'a str {
        &self.input[self.pos..]
    }
    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }
    fn at(&self) -> Span {
        Span {
            start: self.pos,
            end: self.pos + self.peek().map_or(0, char::len_utf8),
            line: self.line,
            column: self.column,
        }
    }
    fn eaten(&self, start: Span) -> Span {
        Span {
            end: self.pos,
            ..start
        }
    }
    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        let crlf = c == '\n' && self.pos > 0 && self.input.as_bytes()[self.pos - 1] == b'\r';
        self.pos += c.len_utf8();
        if c == '\r' || c == '\n' {
            if !crlf {
                self.line += 1;
            }
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(c)
    }
    fn take(&mut self, s: &str) -> bool {
        if !self.rest().starts_with(s) {
            return false;
        }
        for _ in s.chars() {
            self.next();
        }
        true
    }
}

struct Builder {
    rows: Vec<Statement>,
    blank_labels: BTreeSet<String>,
    anonymous: usize,
    memory: usize,
}

impl Builder {
    fn new() -> Self {
        Self {
            rows: Vec::new(),
            blank_labels: BTreeSet::new(),
            anonymous: 0,
            memory: 0,
        }
    }
    fn blank(&mut self, label: Option<&str>, at: Span) -> Result<Term, RdfError> {
        let name = match label {
            Some(s) => s.to_owned(),
            None => {
                self.anonymous += 1;
                // '?' cannot occur in an explicit Turtle blank node label.
                format!("?{}", self.anonymous)
            }
        };
        if self.blank_labels.insert(name.clone()) {
            self.charge(name.len() + 96, at)?;
            if self.blank_labels.len() > MAX_BLANKS {
                return Err(at.limit("blank node count"));
            }
        }
        Ok(Term::Blank(name))
    }
    fn charge(&mut self, n: usize, at: Span) -> Result<(), RdfError> {
        self.memory = self
            .memory
            .checked_add(n)
            .filter(|n| *n <= MAX_MEMORY)
            .ok_or_else(|| at.limit("expanded RDF graph bytes"))?;
        Ok(())
    }
    fn push(
        &mut self,
        subject: &Term,
        predicate: &str,
        object: Term,
        at: Span,
        object_at: Span,
    ) -> Result<(), RdfError> {
        if self.rows.len() == MAX_TRIPLES {
            return Err(at.limit("triple count"));
        }
        if let Term::Literal { lexical, datatype } = &object {
            scalar::check(lexical, datatype, predicate)
                .map_err(|e| object_at.error("InvalidLiteral", e))?;
        }
        self.charge(
            2 * size_of::<Statement>() + subject.bytes() + predicate.len() + object.bytes(),
            at,
        )?;
        self.rows.push(Statement {
            triple: Triple {
                subject: subject.clone(),
                predicate: predicate.to_owned(),
                object,
            },
            span: at,
        });
        Ok(())
    }
}

pub(crate) fn check_input_size(input: &[u8]) -> Result<(), RdfError> {
    if input.len() <= MAX_DOCUMENT {
        return Ok(());
    }
    let prefix = &input[..MAX_DOCUMENT];
    let valid = match std::str::from_utf8(prefix) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&prefix[..e.valid_up_to()]).unwrap_or_default(),
    };
    let mut cursor = Cursor::new(valid);
    while cursor.next().is_some() {}
    let mut at = cursor.at();
    let tail = &input[at.start..];
    let n = tail[0].leading_ones().clamp(1, 4) as usize;
    at.end = at.start + n.min(tail.len());
    Err(at.limit("RDF input bytes"))
}

pub fn parse(format: Format, input: &[u8], base: Option<&str>) -> Result<Vec<Statement>, RdfError> {
    check_input_size(input)?;
    let text = std::str::from_utf8(input).map_err(|err| {
        let valid = std::str::from_utf8(&input[..err.valid_up_to()]).unwrap_or_default();
        let mut c = Cursor::new(valid);
        while c.next().is_some() {}
        let mut at = c.at();
        at.end = at.start + err.error_len().unwrap_or(input.len() - at.start);
        at.syntax("invalid UTF-8")
    })?;
    if let Some(s) = base {
        resolve_iri(s, None).map_err(|e| START.syntax(e))?;
    }
    match format {
        Format::NTriples | Format::Turtle => turtle::document(text, format, base),
        Format::JsonLd => jsonld::document(text, base),
    }
}

pub fn parse_term(
    input: &str,
    base: Option<&str>,
    prefixes: &BTreeMap<String, String>,
) -> Result<Term, RdfError> {
    turtle::single_term(input, base, prefixes)
}

pub fn serialize(format: Format, triples: &[Triple]) -> Result<Vec<u8>, RdfError> {
    output::write(format, triples)
}

#[cfg(test)]
mod profile_tests;
#[cfg(test)]
mod tests;
