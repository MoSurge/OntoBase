use crate::invalid;
use ontobase_traits::Result;
use serde_json::Value;
use std::sync::OnceLock;

pub const VERSION: &str = "2026-07-28";
pub const MAX_FRAME: usize = 1 << 20;
pub fn catalog() -> Result<&'static Value> {
    static CATALOG: OnceLock<Option<Value>> = OnceLock::new();
    CATALOG
        .get_or_init(|| serde_json::from_str(include_str!("tools.json")).ok())
        .as_ref()
        .ok_or_else(|| invalid("catalog", "invalid embedded MCP schemas"))
}
pub fn tool(name: &str) -> Result<&'static Value> {
    catalog()?["tools"]
        .as_array()
        .and_then(|tools| {
            tools
                .iter()
                .find(|tool| tool["name"].as_str() == Some(name))
        })
        .ok_or_else(|| invalid("name", "unknown MCP tool"))
}
fn canonical_unsigned(s: &str) -> bool {
    s == "0" || (!s.is_empty() && !s.starts_with('0') && s.bytes().all(|n| n.is_ascii_digit()))
}
fn pattern(p: &str, s: &str) -> bool {
    match p {
        "^[0-9a-f]{16}$" | "^[0-9a-f]{8}$" => {
            s.len() == if p.contains("16") { 16 } else { 8 }
                && s.bytes()
                    .all(|n| n.is_ascii_digit() || (b'a'..=b'f').contains(&n))
        }
        "^(0|[1-9][0-9]{0,19})$" => canonical_unsigned(s) && s.parse::<u64>().is_ok(),
        "^(0|-?[1-9][0-9]{0,18})$" => {
            s != "-0"
                && canonical_unsigned(s.strip_prefix('-').unwrap_or(s))
                && s.parse::<i64>().is_ok()
        }
        "^[A-Za-z0-9_-]+$" => {
            !s.is_empty()
                && s.bytes()
                    .all(|n| n.is_ascii_alphanumeric() || n == b'-' || n == b'_')
        }
        "^-?(0|[1-9][0-9]*)(\\.[0-9]+)?$" => {
            let n = s.strip_prefix('-').unwrap_or(s);
            let mut parts = n.split('.');
            parts.next().is_some_and(canonical_unsigned)
                && parts
                    .next()
                    .is_none_or(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
                && parts.next().is_none()
        }
        _ => false,
    }
}
/// The fixed release schemas use this closed vocabulary. Input and output are
/// checked at the same boundary, including every nested union and reference.
fn matches(v: &Value, s: &Value, root: &Value) -> bool {
    if let Some(parts) = s["allOf"].as_array()
        && !parts.iter().all(|p| matches(v, p, root))
    {
        return false;
    }
    if let (Some(test), Some(then)) = (s.get("if"), s.get("then"))
        && matches(v, test, root)
        && !matches(v, then, root)
    {
        return false;
    }
    if let (Some(fields), Some(obj)) = (s["properties"].as_object(), v.as_object()) {
        for (k, child) in obj {
            if let Some(sub) = fields.get(k) {
                if !matches(child, sub, root) {
                    return false;
                }
            } else if s["additionalProperties"] == false {
                return false;
            }
        }
    }

    if let Some(reference) = s["$ref"].as_str() {
        return reference
            .strip_prefix('#')
            .and_then(|p| root.pointer(p))
            .is_some_and(|r| matches(v, r, root));
    }
    if let Some(values) = s["oneOf"].as_array()
        && values.iter().filter(|alt| matches(v, alt, root)).count() != 1
    {
        return false;
    }
    if let Some(values) = s["anyOf"].as_array()
        && !values.iter().any(|alt| matches(v, alt, root))
    {
        return false;
    }
    if let Some(item) = s.get("const")
        && item != v
    {
        return false;
    }
    if let Some(values) = s["enum"].as_array()
        && !values.contains(v)
    {
        return false;
    }
    let length = |number: usize, min: &str, max: &str| {
        s[min].as_u64().is_none_or(|n| number as u64 >= n)
            && s[max].as_u64().is_none_or(|n| number as u64 <= n)
    };
    if let Some(required) = s["required"].as_array()
        && !required
            .iter()
            .all(|name| name.as_str().is_some_and(|key| v.get(key).is_some()))
    {
        return false;
    }
    match s["type"].as_str() {
        None => true,
        Some("object") => v.is_object(),
        Some("array") => v.as_array().is_some_and(|a| {
            length(a.len(), "minItems", "maxItems")
                && a.iter().all(|e| matches(e, &s["items"], root))
        }),
        Some("string") => v.as_str().is_some_and(|v| {
            length(v.chars().count(), "minLength", "maxLength")
                && s["pattern"].as_str().is_none_or(|p| pattern(p, v))
        }),
        Some("integer" | "number") => v.as_f64().is_some_and(|n| {
            n.is_finite()
                && (s["type"] != "integer" || v.is_i64() || v.is_u64())
                && s["minimum"].as_f64().is_none_or(|min| n >= min)
                && s["exclusiveMinimum"].as_f64().is_none_or(|min| n > min)
                && s["maximum"].as_f64().is_none_or(|max| n <= max)
        }),
        Some("null") => v.is_null(),
        Some("boolean") => v.is_boolean(),
        _ => false,
    }
}
pub fn check(v: &Value, s: &Value) -> Result<()> {
    // Embedded callers may supply a Value constructed in memory with none
    // of the transport decoder's byte/depth limits.
    fn measure(v: &Value, depth: usize, left: &mut usize) -> bool {
        if depth > 120 || *left == 0 {
            return false;
        }
        *left -= 1;
        match v {
            Value::Array(a) => a.iter().all(|c| measure(c, depth + 1, left)),
            Value::Object(o) => o.iter().all(|(k, c)| {
                if k.len() > *left {
                    return false;
                }
                *left -= k.len();
                measure(c, depth + 1, left)
            }),
            Value::String(s) => {
                if s.len() > *left {
                    return false;
                }
                *left -= s.len();
                true
            }
            _ => true,
        }
    }
    let mut left = MAX_FRAME;
    if !measure(v, 0, &mut left) {
        return Err(invalid("tool budget", "value exceeds byte or depth budget"));
    }
    if matches(v, s, s) {
        Ok(())
    } else {
        Err(invalid(
            "tool schema",
            "value violates the advertised wire contract",
        ))
    }
}
pub(super) fn string<'a>(obj: &'a Value, key: &'static str) -> Result<&'a str> {
    obj[key]
        .as_str()
        .ok_or_else(|| invalid(key, "expected string"))
}
pub(super) fn items<'a>(obj: &'a Value, key: &'static str) -> Result<&'a Vec<Value>> {
    obj[key]
        .as_array()
        .ok_or_else(|| invalid(key, "expected array"))
}
pub(super) fn stamp(v: &Value) -> Result<ontobase_traits::TimestampNs> {
    v.as_str()
        .and_then(|s| s.parse::<i64>().ok())
        .map(ontobase_traits::TimestampNs)
        .ok_or_else(|| invalid("time", "expected i64 nanoseconds"))
}
