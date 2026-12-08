//! Bind ADR-022's standard reification fields to portable logical assertions.
//! Authorization and validation of claimed proofs belong to the pinned host.
use super::{
    MAX_MEMORY, MAX_TRIPLES, RdfError, START, Span, Statement, Term, Triple, XSD, timestamp,
    timestamp_lexical,
};
use ontobase_traits::{Confidence, FactKind, TimestampNs, TrustTier};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const OB: &str = "urn:ontobase:rdf:v1:";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
type Result<T> = std::result::Result<T, RdfError>;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub id: Term,
    pub valid_start: i64,
    pub valid_end: Option<i64>,
    pub confidence_bits: u16,
    #[serde(with = "kind_name")]
    pub kind: FactKind,
    #[serde(with = "trust_name")]
    pub reported_trust: TrustTier,
    pub namespace: String,
    pub source_commit: u64,
    pub source: Option<Term>,
    pub policy_refs: Vec<String>,
    pub premises: Vec<Term>,
}

mod kind_name {
    use super::*;
    pub(super) fn name(v: FactKind) -> &'static str {
        match v {
            FactKind::Stated => "Stated",
            FactKind::Inferred => "Inferred",
        }
    }
    pub(super) fn parse(s: &str) -> Option<FactKind> {
        match s {
            "Stated" => Some(FactKind::Stated),
            "Inferred" => Some(FactKind::Inferred),
            _ => None,
        }
    }
    pub(super) fn serialize<S: serde::Serializer>(
        v: &FactKind,
        s: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(name(*v))
    }
    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> std::result::Result<FactKind, D::Error> {
        parse(&String::deserialize(d)?)
            .ok_or_else(|| serde::de::Error::custom("invalid RDF fact kind"))
    }
}
mod trust_name {
    use super::*;
    pub(super) fn name(v: TrustTier) -> &'static str {
        match v {
            TrustTier::ExternalUntrusted => "ExternalUntrusted",
            TrustTier::UserDirect => "UserDirect",
            TrustTier::SystemVerified => "SystemVerified",
        }
    }
    pub(super) fn parse(s: &str) -> Option<TrustTier> {
        match s {
            "ExternalUntrusted" => Some(TrustTier::ExternalUntrusted),
            "UserDirect" => Some(TrustTier::UserDirect),
            "SystemVerified" => Some(TrustTier::SystemVerified),
            _ => None,
        }
    }
    pub(super) fn serialize<S: serde::Serializer>(
        v: &TrustTier,
        s: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(name(*v))
    }
    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> std::result::Result<TrustTier, D::Error> {
        parse(&String::deserialize(d)?)
            .ok_or_else(|| serde::de::Error::custom("invalid RDF reported trust"))
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Assertion {
    pub triple: Triple,
    pub metadata: Option<Metadata>,
    pub span: Span,
}

fn shape(at: Span, reason: &'static str) -> RdfError {
    at.error("InvalidReification", reason)
}
fn iri(t: &Term) -> Option<&str> {
    match t {
        Term::Iri(s) => Some(s),
        _ => None,
    }
}
fn typed<'a>(t: &'a Term, ty: &str, at: Span) -> Result<&'a str> {
    match t {
        Term::Literal { lexical, datatype } if datatype.strip_prefix(XSD) == Some(ty) => {
            Ok(lexical)
        }
        _ => Err(shape(at, "incorrect datatype for assertion field")),
    }
}
fn resource(t: &Term, at: Span) -> Result<&Term> {
    if matches!(t, Term::Literal { .. }) {
        Err(shape(at, "resource required for assertion reference"))
    } else {
        Ok(t)
    }
}

type Fields<'a> = BTreeMap<&'a str, BTreeMap<&'a Term, Span>>;
struct Record<'a> {
    fields: Fields<'a>,
    at: Span,
}
impl<'a> Record<'a> {
    fn many(&self, key: &str) -> impl Iterator<Item = (&'a Term, Span)> + '_ {
        self.fields
            .get(key)
            .into_iter()
            .flat_map(|items| items.iter().map(|(&term, &at)| (term, at)))
    }
    fn optional(&self, key: &str) -> Result<Option<(&'a Term, Span)>> {
        let mut items = self.many(key);
        let first = items.next();
        if let Some((_, at)) = items.next() {
            return Err(shape(at, "multiple values for single assertion field"));
        }
        Ok(first)
    }
    fn one(&self, key: &str) -> Result<(&'a Term, Span)> {
        self.optional(key)?
            .ok_or_else(|| shape(self.at, "missing required assertion field"))
    }
    fn text(&self, key: &str, ty: &str) -> Result<&'a str> {
        let (t, at) = self.one(key)?;
        typed(t, ty, at)
    }
    fn symbol(&self, key: &str) -> Result<&'a str> {
        let (t, at) = self.one(key)?;
        iri(t)
            .and_then(|s| s.strip_prefix(OB))
            .ok_or_else(|| shape(at, "invalid assertion vocabulary IRI"))
    }
    fn assertion(&self, id: &Term) -> Result<Assertion> {
        let (ty, at) = self.one("type")?;
        if iri(ty).and_then(|i| i.strip_prefix(RDF)) != Some("Statement") {
            return Err(shape(at, "rdf:Statement type required"));
        }
        let (s, at) = self.one("subject")?;
        let s = resource(s, at)?;
        let (p, at) = self.one("predicate")?;
        let predicate = iri(p).ok_or_else(|| shape(at, "asserted predicate must be an IRI"))?;
        let (o, _) = self.one("object")?;
        let at = self.at;
        let start = timestamp(self.text("validStart", "dateTime")?)
            .map_err(|e| shape(at, e))?
            .0;
        let end = self
            .optional("validEnd")?
            .map(|(v, at)| {
                timestamp(typed(v, "dateTime", at)?)
                    .map(|t| t.0)
                    .map_err(|e| shape(at, e))
            })
            .transpose()?;
        if end.is_some_and(|end| start >= end) {
            return Err(shape(at, "empty or reversed assertion interval"));
        }
        let bits = self
            .text("confidenceBits", "integer")?
            .parse::<u16>()
            .ok()
            .and_then(|v| Confidence::from_bits(v).ok())
            .ok_or_else(|| shape(at, "invalid binary16 confidence"))?
            .to_bits();
        let kind =
            kind_name::parse(self.symbol("kind")?).ok_or_else(|| shape(at, "unknown fact kind"))?;
        let reported_trust = trust_name::parse(self.symbol("reportedTrust")?)
            .ok_or_else(|| shape(at, "unknown reported trust"))?;
        let namespace = self.text("namespace", "string")?;
        if namespace.is_empty() {
            return Err(shape(at, "empty assertion namespace"));
        }
        let source_commit = self
            .text("sourceCommit", "integer")?
            .parse::<u64>()
            .map_err(|_| shape(at, "invalid source epoch"))?;
        let policy_refs = self
            .many("policyRef")
            .map(|(t, at)| {
                iri(t)
                    .map(str::to_owned)
                    .ok_or_else(|| shape(at, "policy reference must be an IRI"))
            })
            .collect::<Result<_>>()?;
        let premises = self
            .many("premise")
            .map(|(t, at)| resource(t, at).cloned())
            .collect::<Result<_>>()?;
        let metadata = Metadata {
            id: id.clone(),
            valid_start: start,
            valid_end: end,
            confidence_bits: bits,
            kind,
            reported_trust,
            namespace: namespace.into(),
            source_commit,
            source: self.optional("source")?.map(|(t, _)| t.clone()),
            policy_refs,
            premises,
        };
        Ok(Assertion {
            triple: Triple {
                subject: s.clone(),
                predicate: predicate.into(),
                object: o.clone(),
            },
            metadata: Some(metadata),
            span: at,
        })
    }
}

/// Ordinary reification stays in the business graph. At least one reserved ob:
/// predicate identifies a portable assertion record and requires its entire shape.
pub fn decode(rows: &[Statement]) -> Result<Vec<Assertion>> {
    if rows.len() > MAX_TRIPLES {
        return Err(START.limit("triple count"));
    }
    let mut records: BTreeMap<&Term, Record> = BTreeMap::new();
    for row in rows {
        if let Some(name) = row.triple.predicate.strip_prefix(OB) {
            if !matches!(
                name,
                "validStart"
                    | "validEnd"
                    | "confidenceBits"
                    | "kind"
                    | "reportedTrust"
                    | "namespace"
                    | "sourceCommit"
                    | "source"
                    | "policyRef"
                    | "premise"
            ) {
                return Err(shape(row.span, "unknown reserved assertion predicate"));
            }
            records
                .entry(&row.triple.subject)
                .or_insert_with(|| Record {
                    fields: BTreeMap::new(),
                    at: row.span,
                });
        }
    }
    let mut base = BTreeMap::new();
    for row in rows {
        let p = &row.triple.predicate;
        let key = p.strip_prefix(OB).or_else(|| {
            p.strip_prefix(RDF)
                .filter(|n| matches!(*n, "type" | "subject" | "predicate" | "object"))
        });
        if let Some(record) = records.get_mut(&row.triple.subject)
            && let Some(key) = key
        {
            record
                .fields
                .entry(key)
                .or_default()
                .entry(&row.triple.object)
                .or_insert(row.span);
        } else {
            base.entry(&row.triple).or_insert(row.span);
        }
    }
    let mut result = Vec::new();
    let mut described = BTreeSet::new();
    for (id, record) in &records {
        let item = record.assertion(id)?;
        if !base.contains_key(&item.triple) {
            return Err(shape(record.at, "asserted base triple is absent"));
        }
        if record
            .many("premise")
            .any(|(t, _)| !records.contains_key(t))
        {
            return Err(shape(record.at, "missing premise assertion"));
        }
        described.insert(item.triple.clone());
        result.push(item);
    }
    result.extend(
        base.into_iter()
            .filter(|(t, _)| !described.contains(*t))
            .map(|(t, span)| Assertion {
                triple: t.clone(),
                metadata: None,
                span,
            }),
    );
    Ok(result)
}

fn lit(s: impl ToString, ty: &str) -> Term {
    Term::Literal {
        lexical: s.to_string(),
        datatype: format!("{XSD}{ty}"),
    }
}
fn ob(name: &str) -> Term {
    Term::Iri(format!("{OB}{name}"))
}

/// Reify assertions already admitted by the pinned host. This transform has no
/// authority to enumerate rows, choose a proof, or dereference its premises.
pub fn encode(assertions: &[Assertion]) -> Result<Vec<Triple>> {
    if assertions.len() > MAX_TRIPLES {
        return Err(START.limit("assertion count"));
    }
    let mut ids = BTreeSet::new();
    for item in assertions {
        if let Some(m) = &item.metadata
            && (!ids.insert(&m.id) || matches!(m.id, Term::Literal { .. }))
        {
            return Err(shape(item.span, "assertion IDs must be distinct resources"));
        }
    }
    let mut graph = BTreeSet::new();
    let mut expanded_bytes = 0usize;
    for item in assertions {
        let at = item.span;
        let t = &item.triple;
        if t.predicate.starts_with(OB)
            || (ids.contains(&t.subject)
                && t.predicate
                    .strip_prefix(RDF)
                    .is_some_and(|p| matches!(p, "type" | "subject" | "predicate" | "object")))
        {
            return Err(shape(
                at,
                "asserted base triple uses a reserved metadata field",
            ));
        }
        let payload = t
            .subject
            .bytes()
            .saturating_add(t.predicate.len())
            .saturating_add(t.object.bytes())
            .saturating_add(160);
        expanded_bytes = expanded_bytes.saturating_add(payload);
        if expanded_bytes > MAX_MEMORY {
            return Err(at.limit("reified graph bytes"));
        }
        let Some(m) = &item.metadata else {
            graph.insert(item.triple.clone());
            continue;
        };
        if m.valid_end.is_some_and(|e| m.valid_start >= e) || m.namespace.is_empty() {
            return Err(shape(at, "invalid assertion interval or namespace"));
        }
        let bits = Confidence::from_bits(m.confidence_bits)
            .map_err(|_| shape(at, "invalid binary16 confidence"))?;
        let n = m
            .premises
            .len()
            .saturating_add(m.policy_refs.len())
            .saturating_add(
                11 + usize::from(m.source.is_some()) + usize::from(m.valid_end.is_some()),
            );
        if n > MAX_TRIPLES
            || graph.len().saturating_add(n)
                > MAX_TRIPLES + usize::from(graph.contains(&item.triple))
        {
            return Err(at.limit("reified triple count"));
        }
        expanded_bytes = expanded_bytes
            .saturating_add((160usize.saturating_add(m.id.bytes())).saturating_mul(n))
            .saturating_add(payload)
            .saturating_add(m.namespace.len())
            .saturating_add(m.source.as_ref().map_or(0, Term::bytes));
        for cost in m
            .policy_refs
            .iter()
            .map(String::len)
            .chain(m.premises.iter().map(Term::bytes))
        {
            expanded_bytes = expanded_bytes.saturating_add(cost);
        }
        if expanded_bytes > MAX_MEMORY {
            return Err(at.limit("reified graph bytes"));
        }
        graph.insert(item.triple.clone());
        let mut add = |ns: &str, p: &str, o: Term| {
            graph.insert(Triple {
                subject: m.id.clone(),
                predicate: format!("{ns}{p}"),
                object: o,
            });
        };
        add(RDF, "type", Term::Iri(format!("{RDF}Statement")));
        add(RDF, "subject", item.triple.subject.clone());
        add(RDF, "predicate", Term::Iri(item.triple.predicate.clone()));
        add(RDF, "object", item.triple.object.clone());
        add(
            OB,
            "validStart",
            lit(timestamp_lexical(TimestampNs(m.valid_start)), "dateTime"),
        );
        if let Some(end) = m.valid_end {
            add(
                OB,
                "validEnd",
                lit(timestamp_lexical(TimestampNs(end)), "dateTime"),
            );
        }
        add(OB, "confidenceBits", lit(bits.to_bits(), "integer"));
        add(OB, "kind", ob(kind_name::name(m.kind)));
        add(OB, "reportedTrust", ob(trust_name::name(m.reported_trust)));
        add(OB, "namespace", lit(&m.namespace, "string"));
        add(OB, "sourceCommit", lit(m.source_commit, "integer"));
        if let Some(s) = &m.source {
            add(OB, "source", s.clone());
        }
        for p in &m.policy_refs {
            add(OB, "policyRef", Term::Iri(p.clone()));
        }
        for p in &m.premises {
            if !ids.contains(p) {
                return Err(shape(at, "missing premise assertion"));
            }
            add(OB, "premise", p.clone());
        }
    }
    if graph.len() > MAX_TRIPLES {
        return Err(START.limit("reified triple count"));
    }
    Ok(graph.into_iter().collect())
}
