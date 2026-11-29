#![forbid(unsafe_code)]
//! The stable big-endian identifier and object-key encodings shared by OntoBase backends.

mod codec;
mod decimal;
pub mod dictionary;
mod ids;
#[cfg(test)]
mod tests;

pub use codec::{CodecError, EncodedValue, TimestampNs, Value};
pub use decimal::{Decimal128, DecimalError, DecimalScale};
pub use dictionary::{DictionaryError, StringDictionary};
pub use ids::{ConceptId, EntityId, FactId, IdError, NodeId, PredId};
