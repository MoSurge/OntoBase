//! Exact database scalar types shared by the protocol and embedded bindings.
use crate::invalid;
use ontobase_id::{Decimal128, DecimalScale, EncodedValue, Value as Scalar};
use ontobase_metamodel::Datatype;
use ontobase_traits::{
    BranchName, Error, FactId, NodeId, PredId, Result, StorageBackend, TimestampNs,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn hex<const N: usize>(s: &str) -> Result<[u8; N]> {
    if s.len() != N * 2
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(invalid("identifier", "expected fixed-width lowercase hex"));
    }
    let mut result = [0; N];
    for (i, byte) in result.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)
            .map_err(|e| invalid("identifier", e.to_string()))?;
    }
    Ok(result)
}
pub fn node(s: &str) -> Result<NodeId> {
    NodeId::from_be_bytes(hex(s)?).map_err(|e| invalid("node", e.to_string()))
}
pub fn node_hex(id: NodeId) -> String {
    format!("{:016x}", u64::from_be_bytes(id.to_be_bytes()))
}
pub fn fact_id(s: &str) -> Result<FactId> {
    FactId::from_be_bytes(hex(s)?).map_err(|e| invalid("fact_id", e.to_string()))
}
pub fn pred(s: &str) -> Result<PredId> {
    Ok(PredId::new(u32::from_be_bytes(hex(s)?)))
}
pub enum TextMode<'a> {
    Write,
    Read,
    Overlay(&'a mut BTreeMap<u64, String>),
}

async fn text(
    value: &str,
    storage: &dyn StorageBackend,
    branch: &BranchName,
    mode: TextMode<'_>,
) -> Result<Option<EncodedValue>> {
    if let Some(v) = EncodedValue::inline_text(value) {
        return Ok(Some(v));
    }
    if matches!(mode, TextMode::Write) {
        return Ok(Some(EncodedValue::dict_ref(
            storage.intern_text(branch, value).await?,
        )));
    }
    if let Some(id) = storage.lookup_text_id(branch, value).await? {
        return Ok(Some(EncodedValue::dict_ref(id)));
    }
    let TextMode::Overlay(map) = mode else {
        return Ok(None);
    };
    // Stable per-request keys. Check both the persistent vocabulary and collisions
    // with other overlay words before assigning a code. Persistent writes are forbidden.
    let digest = blake3::hash(value.as_bytes());
    let mut prefix = [0; 8];
    prefix.copy_from_slice(&digest.as_bytes()[..8]);
    for probe in 0..1024u64 {
        let id = u64::from_be_bytes(prefix).wrapping_add(probe);
        if let Some(existing) = map.get(&id) {
            if existing == value {
                return Ok(Some(EncodedValue::dict_ref(id)));
            }
            continue;
        }
        match storage.resolve_text(branch, id).await {
            Err(Error::NotFound { .. }) => {
                map.insert(id, value.to_owned());
                return Ok(Some(EncodedValue::dict_ref(id)));
            }
            Ok(existing) if existing == value => return Ok(Some(EncodedValue::dict_ref(id))),
            Ok(_) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(invalid("overlay dictionary", "collision budget exceeded"))
}
pub(crate) fn decimal(source: &str, scale: u8) -> Result<EncodedValue> {
    let digits = source.strip_prefix('-').unwrap_or(source);
    let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
    if int.is_empty()
        || (int.len() > 1 && int.starts_with('0'))
        || source.ends_with('.')
        || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit())
        || source.len() > 42
    {
        return Err(invalid("decimal", "invalid decimal literal"));
    }
    let frac = frac.trim_end_matches('0');
    let value = format!(
        "{}{}{}",
        if source.starts_with('-') { "-" } else { "" },
        int,
        frac
    )
    .parse::<i128>()
    .map_err(|e| invalid("decimal", e.to_string()))?;
    let scale_of = |s| DecimalScale::new(s).map_err(|e| invalid("decimal", e.to_string()));
    let value = Decimal128::new(value, scale_of(frac.len() as u8)?)
        .map_err(|e| invalid("decimal", e.to_string()))?;
    EncodedValue::decimal128(value, Some(scale_of(scale)?))
        .map_err(|e| invalid("decimal", e.to_string()))
}
pub async fn decode_value(
    v: &Value,
    datatype: &Datatype,
    storage: &dyn StorageBackend,
    branch: &BranchName,
    mode: TextMode<'_>,
) -> Result<EncodedValue> {
    value_slot(v, datatype, storage, branch, mode)
        .await?
        .ok_or_else(|| Error::NotFound {
            kind: "text",
            key: "requested value".into(),
        })
}

/// A missing spelling has no possible witness. Keep that outcome distinct from
/// backend, budget and schema errors; the public explanation is simply absent.
pub(crate) async fn lookup_value(
    v: &Value,
    datatype: &Datatype,
    storage: &dyn StorageBackend,
    branch: &BranchName,
) -> Result<Option<EncodedValue>> {
    value_slot(v, datatype, storage, branch, TextMode::Read).await
}

async fn value_slot(
    v: &Value,
    datatype: &Datatype,
    storage: &dyn StorageBackend,
    branch: &BranchName,
    mode: TextMode<'_>,
) -> Result<Option<EncodedValue>> {
    let tag = match datatype {
        Datatype::Node => "node",
        Datatype::Bool => "bool",
        Datatype::Int64 => "i64",
        Datatype::Float64 => "f64",
        Datatype::TimestampNs => "timestamp_ns",
        Datatype::Decimal128 { .. } => "decimal",
        Datatype::Utf8 => "text",
    };
    let map = v
        .as_object()
        .filter(|m| m.len() == 1)
        .ok_or_else(|| invalid("value", "one typed field is required"))?;
    let v = map
        .get(tag)
        .ok_or_else(|| invalid("value", format!("expected {tag}")))?;
    let string = || {
        v.as_str()
            .ok_or_else(|| invalid("value", "expected a string"))
    };
    let int = || {
        let raw = string()?;
        let n = raw
            .parse::<i64>()
            .map_err(|e| invalid("value", e.to_string()))?;
        if raw != n.to_string() {
            return Err(invalid("value", "noncanonical signed integer"));
        }
        Ok(n)
    };
    Ok(Some(match datatype {
        Datatype::Node => EncodedValue::node(node(string()?)?),
        Datatype::Bool => EncodedValue::boolean(
            v.as_bool()
                .ok_or_else(|| invalid("bool", "expected boolean"))?,
        ),
        Datatype::Int64 => EncodedValue::int64(int()?),
        Datatype::Float64 => EncodedValue::float64(
            v.as_f64()
                .filter(|f| f.is_finite())
                .ok_or_else(|| invalid("f64", "expected finite number"))?,
        ),
        Datatype::TimestampNs => EncodedValue::timestamp_ns(TimestampNs(int()?)),
        Datatype::Decimal128 { scale } => decimal(string()?, *scale)?,
        Datatype::Utf8 => return text(string()?, storage, branch, mode).await,
    }))
}
pub async fn encode_value(
    value: EncodedValue,
    datatype: &Datatype,
    storage: &dyn StorageBackend,
    branch: &BranchName,
    overlay: &BTreeMap<u64, String>,
) -> Result<Value> {
    let scale = if let Datatype::Decimal128 { scale } = datatype {
        Some(DecimalScale::new(*scale).map_err(|e| invalid("scale", e.to_string()))?)
    } else {
        None
    };
    Ok(
        match value
            .decode(scale)
            .map_err(|e| invalid("value", e.to_string()))?
        {
            Scalar::Node(id) => json!({"node":node_hex(id)}),
            Scalar::Bool(v) => json!({"bool":v}),
            Scalar::Int64(v) => json!({"i64":v.to_string()}),
            Scalar::Float64(v) if v.is_finite() => json!({"f64":v}),
            Scalar::Float64(_) => return Err(invalid("f64", "non-finite JSON number")),
            Scalar::TimestampNs(v) => json!({"timestamp_ns":v.0.to_string()}),
            Scalar::Decimal128(v) => {
                let coeff = v.coefficient();
                let scale = usize::from(v.scale().get());
                let mut s = format!("{:0width$}", coeff.unsigned_abs(), width = scale + 1);
                if scale > 0 {
                    s.insert(s.len() - scale, '.')
                }
                if coeff < 0 {
                    s.insert(0, '-')
                }
                json!({"decimal":s})
            }
            Scalar::ShortStr(v) => json!({"text":v}),
            Scalar::DictRef(id) => match overlay.get(&id) {
                Some(s) => json!({"text":s}),
                None => json!({"text":storage.resolve_text(branch,id).await?}),
            },
        },
    )
}
