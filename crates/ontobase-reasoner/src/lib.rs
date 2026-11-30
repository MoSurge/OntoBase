//! Query rewriting and incremental entailment for a pinned ontology.
#![forbid(unsafe_code)]

mod dispatch;
pub mod engine;
pub mod explain;
pub mod program;
pub mod sandbox;
pub mod semiring;
mod session;
mod wmc;

pub use session::{EffectiveL1Match, ReasoningSession, SessionOptions, SessionRules};
