//! Content-addressed, bounded VTXF v1 blocks. The input belongs to a single authorized snapshot.
#![forbid(unsafe_code)]
pub mod archive;
mod object;
mod read;
pub mod shred;
#[cfg(test)]
mod tests;
mod write;
use arrow_array::RecordBatch;
use arrow_buffer::Buffer;
use ontobase_traits::{Error, Result};
use std::{error::Error as StdError, path::Path};
type WireResult<T> = std::result::Result<T, Box<dyn StdError + Send + Sync>>;
const MAX_FILE: usize = 256 << 20;
const MAX_ROWS: usize = 65_536;
const MAX_CHUNKS: usize = 256;
const MAX_COLUMNS: usize = 512;
const FORMATS: [&str; 6] = [
    "vortex.struct",
    "vortex.primitive",
    "vortex.bool",
    "vortex.varbin",
    "vortex.decimal",
    "vortex.list",
];
fn wire(err: Box<dyn StdError + Send + Sync>) -> Error {
    Error::Backend {
        operation: "Vortex warm block",
        source: err,
    }
}
/// Serialize bounded batches with identical schemas into flat children of a chunked layout.
pub fn encode(batches: &[RecordBatch]) -> Result<Vec<u8>> {
    write::encode(batches).map_err(wire)
}
/// Read once into aligned owned memory. Returned Arrow arrays keep this allocation alive.
pub fn load(path: &Path) -> Result<Buffer> {
    read::load(path).map_err(wire)
}
/// A projection validates the full physical directory and materializes only requested columns.
/// The digest is supplied by the pinned, authorized archive manifest.
pub fn project(file: &Buffer, digest: blake3::Hash, columns: &[&str]) -> Result<Vec<RecordBatch>> {
    read::decode(file, digest, columns).map_err(wire)
}
