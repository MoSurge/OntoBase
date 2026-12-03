//! Extraction documents use predicate names as keys and arrays of values, so
//! a single-valued field and a many-valued field have the same wire shape.
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::{
    CompiledOntology, Datatype, Literal, ModelError, NodeShape, PathStep, PropertyShape, Result,
};

pub mod extraction;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrammarFormat {
    JsonSchema,
    XGrammar,
}

struct Field<'a> {
    predicate: u32,
    datatype: Datatype,
    min: u32,
    max: Option<u32>,
    rules: Vec<&'a PropertyShape>,
}

impl CompiledOntology {
    /// Export object-local constraints for the requested target classes. Graph
    /// paths and referenced nodes' class membership are checked at commit time.
    /// EBNF emits canonical field order; set uniqueness is a semantic check
    /// performed by the transaction validator. JSON Schema uses uniqueItems.
    pub fn export_constrained_grammar(
        &self,
        target_classes: &[u64],
        format: GrammarFormat,
    ) -> Result<String> {
        self.export_fields(target_classes, format, false)
    }

    fn export_fields(
        &self,
        target_classes: &[u64],
        format: GrammarFormat,
        extraction: bool,
    ) -> Result<String> {
        let ids: BTreeSet<_> = target_classes.iter().copied().collect();
        if ids.is_empty() {
            return Err(ModelError::invalid("select at least one target class"));
        }
        let mut schemas = Vec::new();
        let mut grammars = Vec::new();
        for (n, class) in ids.iter().enumerate() {
            let fields = self.fields(*class, extraction)?;
            match format {
                GrammarFormat::JsonSchema => {
                    let mut props = serde_json::Map::new();
                    let mut required = Vec::new();
                    for (name, field) in &fields {
                        let mut array = json!({"type":"array","uniqueItems":true,"items":self.items_schema(field)?});
                        if field.min != 0 {
                            array["minItems"] = field.min.into();
                            required.push(*name);
                        }
                        if let Some(max) = field.max {
                            array["maxItems"] = max.into();
                        }
                        props.insert((*name).to_owned(), array);
                    }
                    schemas.push(json!({"type":"object","properties":props,"required":required,"additionalProperties":false}));
                }
                GrammarFormat::XGrammar => grammars.push(self.object_grammar(n, &fields, false)?),
            }
        }
        match format {
            GrammarFormat::JsonSchema => {
                let mut schema = json!({"anyOf":schemas});
                schema["$schema"] = "https://json-schema.org/draft/2020-12/schema".into();
                Ok(serde_json::to_string_pretty(&schema)?)
            }
            GrammarFormat::XGrammar => {
                let roots = (0..grammars.len())
                    .map(|n| format!("object{n}"))
                    .collect::<Vec<_>>()
                    .join(" | ");
                Ok(format!(
                    "root ::= {roots}\n{}{}",
                    grammars.join(""),
                    SCALARS
                ))
            }
        }
    }

    fn fields(&self, class: u64, extraction: bool) -> Result<BTreeMap<&str, Field<'_>>> {
        let d = self.definition();
        if !d.tbox.classes.contains_key(&class) {
            return Err(ModelError::invalid("unknown target class"));
        }
        let shapes: Vec<&NodeShape> = d
            .cbox
            .shapes
            .iter()
            .filter(|s| {
                s.target_classes
                    .iter()
                    .any(|&c| self.classes().is_subtype(class, c))
            })
            .collect();
        let mut fields = BTreeMap::new();
        for (&p, property) in &d.tbox.predicates {
            // In extraction-enabled catalogs only the host supplies identity
            // *relations*, provenance and review metadata. The lexical identity
            // field itself remains available to the constrained decoder.
            if extraction
                && d.extraction.is_some_and(|binding| {
                    [
                        binding.source,
                        binding.witness,
                        binding.pending,
                        binding.conflict,
                        d.abox.type_predicate,
                    ]
                    .contains(&p)
                        || d.rbox.same_as == Some(p)
                })
            {
                continue;
            }
            let rules: Vec<_> = shapes
                .iter()
                .flat_map(|s| &s.properties)
                .filter(|r| r.path == [PathStep::Forward(p)])
                .collect();
            let min = rules.iter().filter_map(|r| r.min_count).max().unwrap_or(0);
            let max = rules
                .iter()
                .filter_map(|r| r.max_count)
                .chain(d.rbox.functional.contains(&p).then_some(1))
                .min();
            let permitted = property
                .domain
                .is_none_or(|c| self.classes().is_subtype(class, c))
                && shapes.iter().all(|s| {
                    !s.closed
                        || s.ignored_predicates.contains(&p)
                        || s.properties
                            .iter()
                            .any(|r| r.path == [PathStep::Forward(p)])
                });
            if !permitted && min > 0 || max.is_some_and(|v| v < min) {
                return Err(ModelError::Projection(format!(
                    "incompatible cardinality for {}",
                    property.name
                )));
            }
            if permitted {
                if rules
                    .iter()
                    .filter_map(|r| r.datatype)
                    .any(|dt| dt != property.datatype)
                {
                    return Err(ModelError::Projection(format!(
                        "conflicting datatypes on {}",
                        property.name
                    )));
                }
                if rules.iter().any(|r| {
                    (r.pattern.is_some() && property.datatype != Datatype::Utf8)
                        || (r.class.is_some() && property.datatype != Datatype::Node)
                        || r.min_inclusive
                            .iter()
                            .chain(&r.max_inclusive)
                            .any(|v| !matches_type(v, property.datatype))
                }) {
                    return Err(ModelError::Projection(format!(
                        "incompatible constraint type on {}",
                        property.name
                    )));
                }
                fields.insert(
                    property.name.as_str(),
                    Field {
                        predicate: p,
                        datatype: property.datatype,
                        min,
                        max,
                        rules,
                    },
                );
            }
        }
        Ok(fields)
    }

    fn values(&self, field: &Field<'_>) -> Option<Vec<Value>> {
        let enums: Vec<_> = field
            .rules
            .iter()
            .filter_map(|r| r.allowed_values.as_deref())
            .collect();
        let first = *enums.first()?;
        let mut values = Vec::new();
        for val in first {
            if !matches_type(val, field.datatype) || !enums.iter().all(|vs| vs.contains(val)) {
                continue;
            }
            if !field.rules.iter().all(|r|
                r.min_inclusive.as_ref().is_none_or(|lo|val.compare(lo).is_some_and(|o|!o.is_lt()))&&
                r.max_inclusive.as_ref().is_none_or(|hi|val.compare(hi).is_some_and(|o|!o.is_gt()))&&
                r.pattern.as_ref().is_none_or(|pat|matches!(val,Literal::Utf8(s) if self.pattern(pat).is_some_and(|re|re.is_match(s))))) {continue;}
            let value = as_json(val);
            if !values.contains(&value) {
                values.push(value);
            }
        }
        Some(values)
    }

    fn items_schema(&self, field: &Field<'_>) -> Result<Value> {
        if let Some(v) = self.values(field) {
            return Ok(if v.is_empty() {
                Value::Bool(false)
            } else {
                json!({"enum":v})
            });
        }
        let base = match field.datatype {
            Datatype::Node => json!({"type":"string","pattern":"^0[123][0-9a-f]{14}$"}),
            Datatype::Int64 | Datatype::TimestampNs => {
                json!({"type":"integer","minimum":i64::MIN,"maximum":i64::MAX})
            }
            Datatype::Float64 => json!({"type":"number"}),
            Datatype::Decimal128 { scale } => {
                json!({"type":"string","pattern":"^(0|-?[1-9][0-9]{0,37})$","description":format!("Decimal(38,{scale}) coefficient")})
            }
            Datatype::Utf8 => json!({"type":"string"}),
            Datatype::Bool => json!({"type":"boolean"}),
        };
        let mut clauses = vec![base];
        for rule in &field.rules {
            for (bound, value) in [
                ("minimum", &rule.min_inclusive),
                ("maximum", &rule.max_inclusive),
            ] {
                if let Some(val) = value {
                    if !matches!(
                        val,
                        Literal::Int64(_) | Literal::Float64(_) | Literal::TimestampNs(_)
                    ) {
                        return Err(ModelError::Projection(
                            "ordered string/decimal bounds require graph validation".into(),
                        ));
                    }
                    clauses.push(json!({"type":"number",(bound):as_json(val)}));
                }
            }
            if let Some(pat) = &rule.pattern {
                portable_pattern(pat)?;
                clauses.push(json!({"type":"string","pattern":pat}));
            }
        }
        Ok(if clauses.len() == 1 {
            clauses.remove(0)
        } else {
            json!({"allOf":clauses})
        })
    }

    // Two linear chains encode the optional fields. The second chain carries
    // whether a previous field emitted a value and therefore needs a comma.
    fn object_grammar(
        &self,
        n: usize,
        fields: &BTreeMap<&str, Field<'_>>,
        lark: bool,
    ) -> Result<String> {
        let define = if lark { ": " } else { " ::= " };
        let mut src = format!("object{n}{define}\"{{\" f{n}_0_0 \"}}\"\n");
        for (i, (name, field)) in fields.iter().enumerate() {
            let v = format!("v{n}_{i}");
            let body = self.item_grammar(field, lark)?;
            let max = if body.is_none() { Some(0) } else { field.max };
            if max.is_some_and(|m| m < field.min) {
                return Err(ModelError::Projection(format!(
                    "empty value domain for {name}"
                )));
            }
            if let Some(body) = body {
                src.push_str(&format!("{v}{define}{body}\n"));
            }
            let array = array_grammar(&v, field.min, max);
            let key = serde_json::to_string(&format!("{}:", serde_json::to_string(name)?))?;
            for comma in 0..=1 {
                let separator = if comma == 1 { "\",\" " } else { "" };
                let next = i + 1;
                src.push_str(&format!(
                    "f{n}_{i}_{comma}{define}{separator}{key} {array} f{n}_{next}_1"
                ));
                if field.min == 0 {
                    src.push_str(&format!(" | f{n}_{next}_{comma}"));
                }
                src.push('\n');
            }
        }
        for comma in 0..=1 {
            let empty = if lark { "" } else { "\"\"" };
            src.push_str(&format!("f{n}_{}_{comma}{define}{empty}\n", fields.len()));
        }
        Ok(src)
    }

    fn item_grammar(&self, field: &Field<'_>, lark: bool) -> Result<Option<String>> {
        if let Some(values) = self.values(field) {
            if values.is_empty() {
                return Ok(None);
            }
            let literals = values
                .iter()
                .map(|v| serde_json::to_string(&v.to_string()))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            return Ok(Some(literals.join(" | ")));
        }
        if lark && !matches!(field.datatype, Datatype::Int64 | Datatype::TimestampNs) {
            return Ok(Some(format!("%json {}", self.items_schema(field)?)));
        }
        let patterns: BTreeSet<_> = field
            .rules
            .iter()
            .filter_map(|r| r.pattern.as_deref())
            .collect();
        if !patterns.is_empty() {
            if patterns.len() != 1
                || field.datatype != Datatype::Utf8
                || field
                    .rules
                    .iter()
                    .any(|r| r.min_inclusive.is_some() || r.max_inclusive.is_some())
            {
                return Err(ModelError::Projection(
                    "EBNF cannot project intersecting lexical constraints".into(),
                ));
            }
            let pat = patterns
                .into_iter()
                .next()
                .ok_or_else(|| ModelError::invalid("missing pattern"))?;
            return Ok(Some(pattern_grammar(pat)?));
        }
        let bounded = field
            .rules
            .iter()
            .any(|r| r.min_inclusive.is_some() || r.max_inclusive.is_some());
        let body = match field.datatype {
            Datatype::Node => r#""\"0" [123] [0-9a-f]{14} "\"""#.into(),
            Datatype::Int64 | Datatype::TimestampNs => {
                let number = |v: &Literal| match v {
                    Literal::Int64(x) | Literal::TimestampNs(x) => Some(*x),
                    _ => None,
                };
                let lo = field
                    .rules
                    .iter()
                    .filter_map(|r| r.min_inclusive.as_ref().and_then(number))
                    .max()
                    .unwrap_or(i64::MIN);
                let hi = field
                    .rules
                    .iter()
                    .filter_map(|r| r.max_inclusive.as_ref().and_then(number))
                    .min()
                    .unwrap_or(i64::MAX);
                if lo > hi {
                    return Ok(None);
                }
                if lark {
                    format!("/{}/", integer_range(lo, hi, REGEX))
                } else {
                    integer_range(lo, hi, EBNF)
                }
            }
            _ if bounded => {
                return Err(ModelError::Projection(
                    "EBNF supports numeric bounds on integers and timestamps".into(),
                ));
            }
            Datatype::Float64 => "number".into(),
            Datatype::Decimal128 { .. } => r#""\"" ("0" | "-"? [1-9] [0-9]{0,37}) "\"""#.into(),
            Datatype::Bool => r#""true" | "false""#.into(),
            Datatype::Utf8 => "string".into(),
        };
        Ok(Some(body))
    }
}

const SCALARS: &str = r#"string ::= "\"" char* "\""
char ::= [^"\\\x00-\x1f] | "\\" (["\\/bfnrt] | "u" [0-9A-Fa-f]{4})
number ::= "-"? ("0" | [1-9] [0-9]*) ("." [0-9]+)? ([eE] [+-]? [0-9]+)?
"#;

fn matches_type(v: &Literal, t: Datatype) -> bool {
    matches!(
        (v, t),
        (Literal::Node(_), Datatype::Node)
            | (Literal::Int64(_), Datatype::Int64)
            | (Literal::TimestampNs(_), Datatype::TimestampNs)
            | (Literal::Float64(_), Datatype::Float64)
            | (Literal::Bool(_), Datatype::Bool)
            | (Literal::Decimal128(_), Datatype::Decimal128 { .. })
            | (Literal::Utf8(_), Datatype::Utf8)
    )
}
fn as_json(v: &Literal) -> Value {
    match v {
        Literal::Node(n) => format!("{n:016x}").into(),
        Literal::Int64(n) | Literal::TimestampNs(n) => (*n).into(),
        Literal::Float64(n) => (*n).into(),
        Literal::Decimal128(s) | Literal::Utf8(s) => s.as_str().into(),
        Literal::Bool(v) => (*v).into(),
    }
}

fn array_grammar(v: &str, min: u32, max: Option<u32>) -> String {
    if max == Some(0) {
        return r#""[]""#.into();
    }
    let lo = min.saturating_sub(1);
    let tail = match max {
        Some(1) => String::new(),
        Some(hi) => format!(" (\",\" {v}){{{lo},{}}}", hi - 1),
        None if lo == 0 => format!(" (\",\" {v})*"),
        None => format!(" (\",\" {v}){{{lo},}}"),
    };
    let content = if min == 0 {
        format!("({v}{tail})?")
    } else {
        format!("{v}{tail}")
    };
    format!("\"[\" {content} \"]\"")
}

// Both notations use the same interval decomposition. Only terminal quoting
// and concatenation differ between a compact regex and the v0.1 EBNF rules.
#[derive(Clone, Copy)]
struct Digits {
    quote: &'static str,
    space: &'static str,
}
const EBNF: Digits = Digits {
    quote: "\"",
    space: " ",
};
const REGEX: Digits = Digits {
    quote: "",
    space: "",
};

impl Digits {
    fn literal(self, byte: u8) -> String {
        format!("{q}{}{q}", char::from(byte), q = self.quote)
    }
    fn alternatives(self, options: &[String]) -> String {
        options.join(if self.space.is_empty() { "|" } else { " | " })
    }
}

fn integer_range(lo: i64, hi: i64, notation: Digits) -> String {
    let mut options = Vec::new();
    if lo < 0 {
        options.push(format!(
            "{}{}({})",
            notation.literal(b'-'),
            notation.space,
            unsigned_range(hi.min(-1).unsigned_abs(), lo.unsigned_abs(), notation)
        ));
    }
    if hi >= 0 {
        options.push(unsigned_range(lo.max(0) as u64, hi as u64, notation));
    }
    notation.alternatives(&options)
}

/// Decimal intervals split into a lower fringe, full subtrees and an upper
/// fringe. Their grammar grows with the digit count, not the numeric span.
fn unsigned_range(lo: u64, hi: u64, notation: Digits) -> String {
    let first = lo.to_string();
    let last = hi.to_string();
    let mut parts = Vec::new();
    for n in first.len()..=last.len() {
        let a = if n == first.len() {
            first.clone()
        } else {
            format!("1{}", "0".repeat(n - 1))
        };
        let b = if n == last.len() {
            last.clone()
        } else {
            "9".repeat(n)
        };
        parts.push(digits(a.as_bytes(), b.as_bytes(), notation));
    }
    notation.alternatives(&parts)
}
fn digits(a: &[u8], b: &[u8], notation: Digits) -> String {
    if a.is_empty() {
        return String::new();
    }
    let first = a[0];
    let last = b[0];
    let n = a.len() - 1;
    let space = notation.space;
    let any = match n {
        0 => String::new(),
        1 => format!("{space}[0-9]"),
        _ => format!("{space}[0-9]{{{n}}}"),
    };
    let to_low = a[1..].iter().all(|d| *d == b'0');
    let to_high = b[1..].iter().all(|d| *d == b'9');
    if first == last {
        return if n == 0 {
            notation.literal(first)
        } else {
            format!(
                "{}{space}({})",
                notation.literal(first),
                digits(&a[1..], &b[1..], notation)
            )
        };
    }
    let mut choices = Vec::new();
    if !to_low {
        choices.push(format!(
            "{}{space}({})",
            notation.literal(first),
            digits(&a[1..], &vec![b'9'; n], notation)
        ));
    }
    let x = first + u8::from(!to_low);
    let y = last - u8::from(!to_high);
    if x <= y {
        if x == y {
            choices.push(format!("{}{any}", notation.literal(x)));
        } else {
            choices.push(format!("[{}-{}]{any}", char::from(x), char::from(y)));
        }
    }
    if !to_high {
        choices.push(format!(
            "{}{space}({})",
            notation.literal(last),
            digits(&vec![b'0'; n], &b[1..], notation)
        ));
    }
    notation.alternatives(&choices)
}

// A portable subset of SHACL regex whose matched bytes can be written inside
// a JSON string verbatim. Unsupported patterns get an explicit export error.
fn portable_pattern(p: &str) -> Result<()> {
    if !p.is_ascii()
        || p.contains('\\')
        || p.contains("(?")
        || p.contains("&&")
        || p.contains("--")
        || p.contains("~~")
    {
        Err(ModelError::Projection(
            "regex uses non-portable syntax".into(),
        ))
    } else {
        Ok(())
    }
}
fn pattern_grammar(p: &str) -> Result<String> {
    portable_pattern(p)?;
    let start = p.starts_with('^');
    let end = p.ends_with('$');
    let body = p.strip_prefix('^').unwrap_or(p);
    let body = body.strip_suffix('$').unwrap_or(body);
    let bytes = body.as_bytes();
    let mut parts = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i];
        if ch == b'[' {
            let begin = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b']' {
                if !bytes[i].is_ascii_alphanumeric() && !b"_- ".contains(&bytes[i]) {
                    return Err(ModelError::Projection(
                        "unsupported EBNF character class".into(),
                    ));
                }
                i += 1;
            }
            if i >= bytes.len() {
                return Err(ModelError::Projection("unclosed character class".into()));
            }
            // Wide ASCII ranges can include quote, control or backslash bytes.
            for w in bytes[begin + 1..i].windows(3) {
                if w[1] == b'-' && b"\"\\".iter().any(|v| w[0] <= *v && *v <= w[2]) {
                    return Err(ModelError::Projection(
                        "character class requires JSON escaping".into(),
                    ));
                }
            }
            i += 1;
            parts.push(body[begin..i].to_owned());
        } else if ch.is_ascii_alphanumeric() || b" _-:/".contains(&ch) {
            parts.push(format!("\"{}\"", char::from(ch)));
            i += 1;
        } else {
            return Err(ModelError::Projection(
                "unsupported EBNF regex operand".into(),
            ));
        }
        if let Some(&q) = bytes.get(i) {
            if b"*+?".contains(&q) {
                if let Some(s) = parts.last_mut() {
                    s.push(char::from(q));
                }
                i += 1;
            } else if q == b'{' {
                let a = i;
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b',') {
                    i += 1;
                }
                if bytes.get(i) != Some(&b'}') {
                    return Err(ModelError::Projection("invalid EBNF repetition".into()));
                }
                i += 1;
                if let Some(s) = parts.last_mut() {
                    s.push_str(&body[a..i]);
                }
            }
        }
    }
    let mut seq = vec![r#""\"""#.into()];
    if !start {
        seq.push("char*".into());
    }
    seq.extend(parts);
    if !end {
        seq.push("char*".into());
    }
    seq.push(r#""\"""#.into());
    Ok(seq.join(" "))
}
