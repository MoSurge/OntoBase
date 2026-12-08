#![forbid(unsafe_code)]
//! In-process composition and protocol surfaces for the OntoBase server and SDKs.

pub mod archive;
pub mod binding;
mod embedded;
pub mod extraction;
pub mod interop;
pub mod language;
pub mod mcp;
pub mod memory_api;
pub mod rdf;
pub mod wire;
mod writes;

pub use embedded::{Embedded, QueryFailure};
pub use writes::InputChange;

fn invalid(field: &'static str, reason: impl Into<String>) -> ontobase_traits::Error {
    ontobase_traits::Error::InvalidInput {
        field,
        reason: reason.into(),
    }
}
