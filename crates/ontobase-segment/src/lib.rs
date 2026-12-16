#![deny(unsafe_code)]
//! Canonical big-endian OSEG v1 graph blocks. Directory opening is independent
//! of payload size; sealers and importers perform full structural verification.

mod format;
pub mod graph;
pub mod lake;
mod reader;
pub mod record;
pub mod search;
pub mod search_fields;
pub mod search_fields_v2;
mod set;
pub mod text;
pub mod vector;
pub mod witness;
mod writer;

pub use format::{ExtensionBlock, SegmentError, SegmentHeader, SegmentResult, content_id, inspect};
pub use reader::{Direction, SegmentAliveBitmap, SegmentReader, verify};
pub use set::verify_graph_set;
pub use writer::{attach_extensions, encode_segment};

#[cfg(test)]
mod tests;

fn backend(
    operation: &'static str,
    source: impl std::error::Error + Send + Sync + 'static,
) -> ontobase_traits::Error {
    ontobase_traits::Error::Backend {
        operation,
        source: Box::new(source),
    }
}
fn corrupt(message: &'static str) -> ontobase_traits::Error {
    backend(
        "decode physical fact",
        std::io::Error::new(std::io::ErrorKind::InvalidData, message),
    )
}
fn invalid(field: &'static str, reason: &str) -> ontobase_traits::Error {
    ontobase_traits::Error::InvalidInput {
        field,
        reason: reason.to_owned(),
    }
}
