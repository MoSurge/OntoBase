//! Mapped multimodal vector slots (ADR-018).
mod read;
mod score;
mod search;
mod spec;
pub use search::{DenseSearchOptions, PreparedCoarse};
#[cfg(test)]
mod tests;
mod write;

use super::{SearchBudget, SearchResult, SearchRoute, navigation, quant};
use crate::{
    ExtensionBlock,
    SegmentError::{self, Invalid, TooLarge},
    SegmentReader, SegmentResult,
    format::fixed,
    witness,
};
use ontobase_traits::{
    Bytes, ChangeKind, LocalOrdinal, PredId, RoaringBitmap, TenantId, TimestampNs,
    media_v2::{FieldChange, FieldFormat, FieldValue, Modality, VectorMetric},
};
pub use read::{PreparedQuery, Slot, SlotIndex};
pub use score::{component_work, exact_score, exact_score_for};
pub use spec::{MuveraConfig, RerankPolicy, SlotSpec};
use std::collections::BTreeMap;
pub use write::{SlotField, SlotRow, encode_slots};

const FIRST: u32 = 0x110;
const HEADER: usize = 64;
const DESC: usize = 192;
const ROW: usize = 64;
fn u32be(b: &[u8], i: usize) -> SegmentResult<u32> {
    Ok(u32::from_be_bytes(fixed(b, i)?))
}
fn u64be(b: &[u8], i: usize) -> SegmentResult<u64> {
    Ok(u64::from_be_bytes(fixed(b, i)?))
}
fn aligned(n: usize) -> SegmentResult<usize> {
    n.checked_next_multiple_of(64).ok_or(TooLarge)
}
fn align(v: &mut Vec<u8>) -> SegmentResult<()> {
    v.resize(aligned(v.len())?, 0);
    Ok(())
}
fn physical(e: ontobase_traits::Error) -> SegmentError {
    SegmentError::Search(Box::new(e))
}
pub fn validate_query(format: FieldFormat, q: &FieldValue) -> SegmentResult<()> {
    let valid = match format {
        FieldFormat::Dense {
            dim,
            bit_width,
            metric,
        }
        | FieldFormat::Matryoshka {
            dim,
            bit_width,
            metric,
            ..
        } => {
            (1..=65536).contains(&dim)
                && (1..=9).contains(&bit_width)
                && matches!(
                    metric,
                    VectorMetric::SquaredL2 | VectorMetric::Cosine | VectorMetric::InnerProduct
                )
                && (!matches!(format,FieldFormat::Matryoshka{prefix_dim,..} if prefix_dim==0||prefix_dim>dim))
        }
        FieldFormat::MultiVector { token_dim, metric } => {
            (1..=65536).contains(&token_dim)
                && matches!(metric, VectorMetric::InnerProduct | VectorMetric::Cosine)
        }
        FieldFormat::Binary { bits, metric } => {
            (1..=65536).contains(&bits)
                && matches!(metric, VectorMetric::Hamming | VectorMetric::Tanimoto)
        }
        _ => false,
    };
    if !valid {
        return Err(Invalid("invalid extended query specification"));
    }
    score::check(format, q)
}
