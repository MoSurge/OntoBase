use super::{Dialect, LanguageError, Result, Span};
use ontobase_id::{DecimalScale, Value as Encoded};
use ontobase_metamodel::Datatype;
use serde_json::{Number, Value};
use std::{cmp::Ordering, sync::Arc};

/// Fixed schema scales make comparison within one column a coefficient comparison.
/// For two decimal operands at different scales, checked rescaling also handles
/// magnitudes beyond i128 after alignment without rounding either operand.
#[derive(Clone, Debug)]
pub(super) struct Decimal(pub i128, pub u8);
impl Ord for Decimal {
    fn cmp(&self, rhs: &Self) -> Ordering {
        if self.1 == rhs.1 {
            return self.0.cmp(&rhs.0);
        }
        if self.1 > rhs.1 {
            return rhs.cmp(self).reverse();
        }
        match self.0.checked_mul(10_i128.pow(u32::from(rhs.1 - self.1))) {
            Some(value) => value.cmp(&rhs.0),
            None => self.0.cmp(&0),
        }
    }
}
impl PartialOrd for Decimal {
    fn partial_cmp(&self, rhs: &Self) -> Option<Ordering> {
        Some(self.cmp(rhs))
    }
}
impl PartialEq for Decimal {
    fn eq(&self, rhs: &Self) -> bool {
        self.cmp(rhs) == Ordering::Equal
    }
}
impl Eq for Decimal {}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Cell {
    Null,
    Node(u64),
    Int(i64),
    Float(u64),
    Time(i64),
    Decimal(Decimal),
    Bool(bool),
    Text(Arc<str>),
}
impl Cell {
    pub fn float(x: f64) -> Option<Self> {
        if !x.is_finite() {
            return None;
        }
        let bits = if x == 0. { 0 } else { x.to_bits() };
        Some(Self::Float(if bits >> 63 == 1 {
            !bits
        } else {
            bits ^ (1 << 63)
        }))
    }
    pub fn json(&self, dialect: Dialect) -> Result<Value> {
        Ok(match self {
            Self::Null => Value::Null,
            Self::Node(x) => Value::String(format!("{x:016x}")),
            Self::Int(x) | Self::Time(x) => Value::String(x.to_string()),
            Self::Bool(x) => Value::Bool(*x),
            Self::Text(x) => Value::String(x.to_string()),
            Self::Float(bits) => {
                let bits = if bits >> 63 == 1 {
                    bits ^ (1 << 63)
                } else {
                    !bits
                };
                Value::Number(
                    Number::from_f64(f64::from_bits(bits))
                        .ok_or_else(|| LanguageError::internal(dialect))?,
                )
            }
            Self::Decimal(Decimal(n, scale)) => {
                let mut digits = format!(
                    "{:0width$}",
                    n.unsigned_abs(),
                    width = usize::from(*scale) + 1
                );
                if *scale > 0 {
                    digits.insert(digits.len() - usize::from(*scale), '.');
                }
                if *n < 0 {
                    digits.insert(0, '-');
                }
                Value::String(digits)
            }
        })
    }
    pub fn bytes(&self) -> usize {
        size_of::<Self>()
            + match self {
                Self::Text(s) => s.len(),
                _ => 0,
            }
    }
}
fn decimal(s: &str, scale: u8) -> Option<Decimal> {
    let raw = crate::wire::decimal(s, scale).ok()?;
    let Encoded::Decimal128(n) =
        Encoded::decode(raw.as_bytes(), Some(DecimalScale::new(scale).ok()?)).ok()?
    else {
        return None;
    };
    Some(Decimal(n.coefficient(), scale))
}
pub(super) fn parameter(d: Dialect, span: Span, t: Datatype, v: &Value) -> Result<Cell> {
    let signed = || v.as_i64().or_else(|| v.as_str()?.parse().ok());
    let cell = match t {
        Datatype::Node => v
            .as_str()
            .and_then(|s| crate::wire::node(s).ok())
            .map(|n| Cell::Node(u64::from_be_bytes(n.to_be_bytes()))),
        Datatype::Int64 => signed().map(Cell::Int),
        Datatype::TimestampNs => signed().map(Cell::Time),
        Datatype::Float64 => v.as_f64().and_then(Cell::float),
        Datatype::Bool => v.as_bool().map(Cell::Bool),
        Datatype::Utf8 => v.as_str().map(|s| Cell::Text(s.into())),
        Datatype::Decimal128 { scale } => v
            .as_str()
            .and_then(|s| decimal(s, scale))
            .map(Cell::Decimal),
    };
    cell.ok_or_else(|| {
        LanguageError::typed(
            d,
            span,
            "parameter does not match its declared type or exact decimal scale",
        )
    })
}
