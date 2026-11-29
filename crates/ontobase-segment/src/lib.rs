#![forbid(unsafe_code)]
//! Canonical big-endian OSEG v1 graph blocks. Directory opening is independent
//! of payload size; sealers and importers perform full structural verification.

mod format;
pub mod graph;
mod reader;
mod set;
mod writer;

pub use format::{SegmentError, SegmentHeader, SegmentResult, content_id, inspect};
pub use reader::{Direction, SegmentAliveBitmap, SegmentReader, verify};
pub use set::verify_graph_set;
pub use writer::encode_segment;

#[cfg(test)]
mod tests;
