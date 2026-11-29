use std::borrow::Cow;
use std::str::Utf8Error;
use thiserror::Error;

use crate::{
    ConceptId, Decimal128, DecimalError, DecimalScale, DictionaryError, EntityId, FactId, IdError,
    NodeId, StringDictionary,
};

const INT: u8 = 0x10;
const FLOAT: u8 = 0x11;
const TIMESTAMP: u8 = 0x12;
const DECIMAL: u8 = 0x13;
const BOOL: u8 = 0x14;
const SHORT: u8 = 0x20;
const DICT: u8 = 0x30;
const SIGN: u64 = 1 << 63;
const CANONICAL_NAN: u64 = 0x7ff8_0000_0000_0000;

#[derive(Debug, Error)]
pub enum CodecError {
    #[error("missing value tag")]
    EmptyKey,
    #[error("unknown value tag {0:#04x}")]
    UnknownTag(u8),
    #[error("tag {tag:#04x} expects {expected} bytes, found {actual}")]
    WrongLength {
        tag: u8,
        expected: usize,
        actual: usize,
    },
    #[error("invalid boolean byte {0:#04x}")]
    InvalidBoolean(u8),
    #[error("noncanonical floating-point encoding")]
    NoncanonicalFloat,
    #[error("nonzero byte after inline string padding")]
    InvalidPadding,
    #[error("expected a string key")]
    NotText,
    #[error(transparent)]
    InvalidUtf8(#[from] Utf8Error),
    #[error(transparent)]
    Id(#[from] IdError),
    #[error(transparent)]
    Decimal(#[from] DecimalError),
    #[error(transparent)]
    Dictionary(#[from] DictionaryError),
}

/// Signed UTC nanoseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct TimestampNs(pub i64);

/// An owned, validated object slot. Compare keys of the same scalar type (and
/// predicate scale for decimals) to range-scan by value. DictRef sorts by ID.
/// All constructors keep the unused tail zeroed, so derived order on `bytes`
/// agrees with lexicographic order on `as_bytes()` for every supported tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EncodedValue {
    bytes: [u8; 17],
    len: u8,
}

impl EncodedValue {
    fn tagged(tag: u8, payload: &[u8]) -> Self {
        let mut bytes = [0; 17];
        bytes[0] = tag;
        let len = 1 + payload.len();
        bytes[1..len].copy_from_slice(payload);
        Self {
            bytes,
            len: len as u8,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }

    /// Read a complete physical slot. Reject malformed keys and alternative
    /// encodings of canonical values so they cannot split a range scan.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CodecError> {
        Value::decode(bytes, None)?;
        Ok(Self::tagged(bytes[0], &bytes[1..]))
    }

    pub fn node(id: NodeId) -> Self {
        let bytes = id.to_be_bytes();
        Self::tagged(bytes[0], &bytes[1..])
    }

    pub fn int64(value: i64) -> Self {
        Self::tagged(INT, &((value as u64) ^ SIGN).to_be_bytes())
    }

    pub fn timestamp_ns(value: TimestampNs) -> Self {
        Self::tagged(TIMESTAMP, &((value.0 as u64) ^ SIGN).to_be_bytes())
    }

    pub fn float64(value: f64) -> Self {
        let bits = canonical_float_bits(value);
        let ordered = if bits & SIGN == 0 { bits ^ SIGN } else { !bits };
        Self::tagged(FLOAT, &ordered.to_be_bytes())
    }

    /// Store at the predicate's fixed scale, defaulting to 18 in its absence.
    /// Only the sign-flipped coefficient is stored after the tag.
    pub fn decimal128(
        value: Decimal128,
        predicate_scale: Option<DecimalScale>,
    ) -> Result<Self, DecimalError> {
        let scaled = value.rescale(predicate_scale.unwrap_or_default())?;
        let ordered = (scaled.coefficient() as u128) ^ (1 << 127);
        Ok(Self::tagged(DECIMAL, &ordered.to_be_bytes()))
    }

    pub fn boolean(value: bool) -> Self {
        Self::tagged(BOOL, &[u8::from(value)])
    }

    /// Return the canonical inline encoding when the text fits the short slot.
    pub fn inline_text(value: &str) -> Option<Self> {
        if value.len() <= 7 && !value.as_bytes().contains(&0) {
            let mut payload = [0; 7];
            payload[..value.len()].copy_from_slice(value.as_bytes());
            Some(Self::tagged(SHORT, &payload))
        } else {
            None
        }
    }

    /// Inline up to seven NUL-free UTF-8 bytes; intern all remaining strings.
    pub fn text(value: &str, dictionary: &mut StringDictionary) -> Result<Self, DictionaryError> {
        match Self::inline_text(value) {
            Some(inline) => Ok(inline),
            None => dictionary.intern(value).map(Self::dict_ref),
        }
    }

    /// Reference a string previously interned in the current storage dictionary.
    pub fn dict_ref(id: u64) -> Self {
        Self::tagged(DICT, &id.to_be_bytes())
    }

    pub fn decode(&self, predicate_scale: Option<DecimalScale>) -> Result<Value<'_>, CodecError> {
        Value::decode(self.as_bytes(), predicate_scale)
    }

    pub fn resolve_text(&self, dictionary: &StringDictionary) -> Result<Cow<'_, str>, CodecError> {
        match self.decode(None)? {
            Value::ShortStr(value) => Ok(Cow::Borrowed(value)),
            Value::DictRef(id) => Ok(Cow::Owned(dictionary.resolve(id)?)),
            _ => Err(CodecError::NotText),
        }
    }
}

fn canonical_float_bits(value: f64) -> u64 {
    if value.is_nan() {
        CANONICAL_NAN
    } else if value == 0.0 {
        0
    } else {
        value.to_bits()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value<'a> {
    Node(NodeId),
    Int64(i64),
    Float64(f64),
    TimestampNs(TimestampNs),
    Decimal128(Decimal128),
    Bool(bool),
    ShortStr(&'a str),
    DictRef(u64),
}

/// The dispatch below has already consumed one tag byte.
fn payload<const N: usize>(bytes: &[u8]) -> Result<&[u8; N], CodecError> {
    bytes[1..].try_into().map_err(|_| CodecError::WrongLength {
        tag: bytes[0],
        expected: N + 1,
        actual: bytes.len(),
    })
}

impl<'a> Value<'a> {
    /// Decode an entire slot, borrowing inline strings directly from the key.
    pub fn decode(
        bytes: &'a [u8],
        predicate_scale: Option<DecimalScale>,
    ) -> Result<Self, CodecError> {
        let tag = *bytes.first().ok_or(CodecError::EmptyKey)?;
        Ok(match tag {
            ConceptId::TAG | EntityId::TAG | FactId::TAG => {
                let raw = bytes.try_into().map_err(|_| CodecError::WrongLength {
                    tag,
                    expected: 8,
                    actual: bytes.len(),
                })?;
                Self::Node(NodeId::from_be_bytes(raw)?)
            }
            INT => Self::Int64((u64::from_be_bytes(*payload(bytes)?) ^ SIGN) as i64),
            TIMESTAMP => Self::TimestampNs(TimestampNs(
                (u64::from_be_bytes(*payload(bytes)?) ^ SIGN) as i64,
            )),
            FLOAT => {
                let ordered = u64::from_be_bytes(*payload(bytes)?);
                let bits = if ordered & SIGN == 0 {
                    !ordered
                } else {
                    ordered ^ SIGN
                };
                let value = f64::from_bits(bits);
                if canonical_float_bits(value) != bits {
                    return Err(CodecError::NoncanonicalFloat);
                }
                Self::Float64(value)
            }
            DECIMAL => {
                let coefficient = (u128::from_be_bytes(*payload(bytes)?) ^ (1 << 127)) as i128;
                Self::Decimal128(Decimal128::new(
                    coefficient,
                    predicate_scale.unwrap_or_default(),
                )?)
            }
            BOOL => match payload::<1>(bytes)?[0] {
                0 => Self::Bool(false),
                1 => Self::Bool(true),
                other => return Err(CodecError::InvalidBoolean(other)),
            },
            SHORT => {
                let padded = payload::<7>(bytes)?;
                let end = padded
                    .iter()
                    .position(|&byte| byte == 0)
                    .unwrap_or(padded.len());
                if padded[end..].iter().any(|&byte| byte != 0) {
                    return Err(CodecError::InvalidPadding);
                }
                Self::ShortStr(std::str::from_utf8(&padded[..end])?)
            }
            DICT => Self::DictRef(u64::from_be_bytes(*payload(bytes)?)),
            other => return Err(CodecError::UnknownTag(other)),
        })
    }
}
