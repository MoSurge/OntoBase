//! Schema-bound, versioned extraction formats and typed pre-write validation.
use super::Field;
use crate::{CompiledOntology, Datatype, Literal, ModelError, Result};
use serde::de::{Deserialize, Deserializer, Error as _, MapAccess, Visitor};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// The v0.2 grammar API. v0.1 callers retain the original two-variant enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GrammarFormat {
    JsonSchema,
    XGrammar,
    LLGuidance,
}

// Keep member names until the complete raw object has passed duplicate checks.
struct RawFields(BTreeMap<String, Vec<Value>>);

/// Each predicate has one datatype. Borrow long strings and compare converted
/// scalar words to detect collisions without serializing values a second time.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum TermKey<'a> {
    Word(u64),
    Integer(i64),
    Text(&'a str),
    Bool(bool),
}

impl<'a> From<&'a Literal> for TermKey<'a> {
    fn from(value: &'a Literal) -> Self {
        match value {
            Literal::Node(id) => Self::Word(*id),
            Literal::Float64(number) => Self::Word(number.to_bits()),
            Literal::Int64(number) | Literal::TimestampNs(number) => Self::Integer(*number),
            Literal::Decimal128(text) | Literal::Utf8(text) => Self::Text(text),
            Literal::Bool(boolean) => Self::Bool(*boolean),
        }
    }
}

impl<'de> Deserialize<'de> for RawFields {
    fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct FieldsVisitor;
        impl<'de> Visitor<'de> for FieldsVisitor {
            type Value = RawFields;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an extraction object with one array per property")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<RawFields, A::Error> {
                let mut fields = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if fields.contains_key(&key) {
                        return Err(A::Error::custom("duplicate extraction property"));
                    }
                    fields.insert(key, map.next_value()?);
                }
                Ok(RawFields(fields))
            }
        }
        de.deserialize_map(FieldsVisitor)
    }
}

impl CompiledOntology {
    pub fn export_extraction_grammar(
        &self,
        classes: &[u64],
        format: GrammarFormat,
    ) -> Result<String> {
        match format {
            GrammarFormat::JsonSchema => {
                self.export_fields(classes, super::GrammarFormat::JsonSchema, true)
            }
            GrammarFormat::XGrammar => {
                self.export_fields(classes, super::GrammarFormat::XGrammar, true)
            }
            GrammarFormat::LLGuidance => self.llguidance(classes),
        }
    }

    fn llguidance(&self, classes: &[u64]) -> Result<String> {
        let classes: BTreeSet<_> = classes.iter().copied().collect();
        if classes.is_empty() {
            return Err(ModelError::invalid("select at least one target class"));
        }
        let roots = (0..classes.len())
            .map(|i| format!("object{i}"))
            .collect::<Vec<_>>();
        let mut grammar = format!("%llguidance {{}}\nstart: {}\n", roots.join(" | "));
        for (index, class) in classes.into_iter().enumerate() {
            grammar.push_str(&self.object_grammar(index, &self.fields(class, true)?, true)?);
        }
        Ok(grammar)
    }

    /// Decode one raw document under this compiled ontology. Referenced node
    /// classes and nonlocal paths are validated against the transaction view.
    pub fn decode_extraction(
        &self,
        target_class: u64,
        document: &[u8],
    ) -> Result<BTreeMap<u32, Vec<Literal>>> {
        if document.len() > 1 << 20 {
            return Err(ModelError::Budget("extraction document bytes"));
        }
        let mut input = serde_json::from_slice::<RawFields>(document)?.0;
        let mut result = BTreeMap::new();
        for (name, field) in self.fields(target_class, true)? {
            let raw = input.remove(name).unwrap_or_default();
            if raw.len() < field.min as usize
                || field.max.is_some_and(|max| raw.len() > max as usize)
            {
                return Err(ModelError::invalid(format!(
                    "invalid extraction cardinality for {name}"
                )));
            }
            let mut values = Vec::with_capacity(raw.len());
            for value in raw {
                let literal = self.decode_field(&field, value).ok_or_else(|| {
                    ModelError::invalid(format!("invalid extraction value for {name}"))
                })?;
                values.push(literal);
            }
            if values.len() > 1 {
                let mut seen = BTreeSet::new();
                if values.iter().any(|v| !seen.insert(TermKey::from(v))) {
                    return Err(ModelError::invalid(format!(
                        "duplicate extraction value for {name}"
                    )));
                }
            }
            if !values.is_empty() {
                result.insert(field.predicate, values);
            }
        }
        if !input.is_empty() {
            return Err(ModelError::invalid(
                "unknown or inapplicable extraction property",
            ));
        }
        Ok(result)
    }

    fn decode_field(&self, field: &Field<'_>, value: Value) -> Option<Literal> {
        let literal = match (field.datatype, value) {
            (Datatype::Node, Value::String(s))
                if s.len() == 16
                    && s.bytes()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) =>
            {
                Literal::Node(u64::from_str_radix(&s, 16).ok()?)
            }
            (Datatype::Int64, Value::Number(n)) => Literal::Int64(n.as_i64()?),
            (Datatype::TimestampNs, Value::Number(n)) => Literal::TimestampNs(n.as_i64()?),
            (Datatype::Float64, Value::Number(n)) => {
                let f = n.as_f64()?;
                Literal::Float64(if f == 0.0 { 0.0 } else { f })
            }
            (Datatype::Decimal128 { .. }, Value::String(s)) => Literal::Decimal128(s),
            (Datatype::Utf8, Value::String(s)) => Literal::Utf8(s),
            (Datatype::Bool, Value::Bool(b)) => Literal::Bool(b),
            _ => return None,
        };
        literal.check().ok()?;
        field.rules.iter().all(|r| {
            r.allowed_values.as_ref().is_none_or(|values| values.contains(&literal))
                && r.min_inclusive.as_ref().is_none_or(|lo| literal.compare(lo).is_some_and(|o| !o.is_lt()))
                && r.max_inclusive.as_ref().is_none_or(|hi| literal.compare(hi).is_some_and(|o| !o.is_gt()))
                && r.pattern.as_ref().is_none_or(|pat| matches!(&literal, Literal::Utf8(s) if self.pattern(pat).is_some_and(|re| re.is_match(s))))
        }).then_some(literal)
    }
}
