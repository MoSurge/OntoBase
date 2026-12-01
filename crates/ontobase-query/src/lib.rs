//! Snapshot-scoped graph query planning and execution.
#![forbid(unsafe_code)]

mod graph;
use graph::GraphRelation;
mod session;
pub use session::{QueryEngine, QueryRelation, QuerySession};

pub mod federation;

pub mod join;

pub mod planner;

pub mod retrieval;
