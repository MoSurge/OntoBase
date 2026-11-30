//! Query rewriting and incremental entailment for a pinned ontology.
#![forbid(unsafe_code)]

mod dispatch;
pub mod engine;
pub mod program;
mod session;

pub use session::ReasoningSession;
