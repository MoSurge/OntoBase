//! Backend-neutral contracts shared by the OntoBase engine and its plugins.
#![forbid(unsafe_code)]

mod action;
mod alias;
mod bundle;
mod lake;
pub use lake::*;
mod catalog;
mod explain;
mod extraction;
pub use extraction::*;
mod federation;
mod media;
mod memory;
pub use memory::*;
mod rdf;
mod reasoning;
pub use rdf::*;
mod security;
mod semantics;
mod storage;

pub use action::*;
pub use alias::*;
pub use async_trait::async_trait;
pub use bundle::*;
pub use bytes::Bytes;
pub use catalog::*;
pub use explain::*;
pub use federation::*;
pub use media::*;
pub use ontobase_id::{ConceptId, DecimalScale, EncodedValue, FactId, NodeId, PredId, TimestampNs};
pub use reasoning::*;
pub use roaring::RoaringBitmap;
pub use security::*;
pub use semantics::*;
pub use storage::*;

use std::time::Duration;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

/// Machine-readable SHACL validation result at a candidate write snapshot.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConstraintViolation {
    pub focus_node: NodeId,
    pub shape_id: String,
    pub constraint: String,
    pub path: Vec<String>,
    pub message: String,
}

/// Failures shared across the plugin boundary. Backend failures preserve their cause.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    #[error("managed memory interval conflicts with the authoritative timeline")]
    MemoryTimelineConflict,
    #[error("branch identity or lease fencing token is no longer current")]
    Fenced,
    #[error("write lease expired before commit")]
    LeaseExpired,
    /// The Stated transaction is durable even when the subsequent entailment notification fails.
    #[error("source commit {epoch:?} is durable; entailment failed: {source}")]
    SourceCommitted {
        epoch: CommitEpoch,
        source: Box<Error>,
    },
    #[error(
        "reasoning at {epoch:?}, SCC {stratum:?}, rule {rule:?} exceeded {resource}: {used} (limit {limit})"
    )]
    ReasoningBudget {
        epoch: CommitEpoch,
        stratum: Option<usize>,
        rule: Option<String>,
        resource: &'static str,
        used: usize,
        limit: usize,
    },
    #[error("source commit {requested:?} is not entailed (available: {available:?})")]
    NotEntailed {
        requested: CommitEpoch,
        available: Option<CommitEpoch>,
    },
    #[error("backend does not support {operation}")]
    Unsupported { operation: &'static str },
    #[error("candidate write violates graph constraints")]
    ConstraintViolations {
        violations: Vec<ConstraintViolation>,
    },
    #[error("invalid {field}: {reason}")]
    InvalidInput { field: &'static str, reason: String },
    #[error("{kind} not found: {key}")]
    NotFound { kind: &'static str, key: String },
    #[error("POS index is disabled for predicate {predicate:?}")]
    PosIndexDisabled { predicate: PredId },
    #[error("commit conflict: expected {expected:?}, found {actual:?}")]
    Conflict {
        expected: CommitEpoch,
        actual: CommitEpoch,
    },
    #[error("permission denied")]
    PermissionDenied,
    #[error("idempotency key is bound to different action parameters")]
    IdempotencyConflict,
    #[error("{operation} was cancelled")]
    Cancelled { operation: &'static str },
    #[error("{operation} exceeded its timeout of {timeout:?}")]
    Timeout {
        operation: &'static str,
        timeout: Duration,
    },
    #[error("backend operation {operation} failed: {source}")]
    Backend {
        operation: &'static str,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}
