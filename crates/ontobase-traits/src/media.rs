use crate::{FactRecord, NodeId};
use std::sync::Arc;

/// Persisted vector metadata always includes the metric; additional metrics
/// require a new discriminant in both the journal and OSEG directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum VectorMetric {
    SquaredL2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FieldFormat {
    Dense {
        dim: u32,
        bit_width: u8,
        metric: VectorMetric,
    },
    Text,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FieldValue {
    Dense(Arc<[f32]>),
    Text(Arc<str>),
}

/// One field version and its authorization/valid-time witness. A withdrawal
/// suppresses exactly this subject/predicate/model/modality/valid-start.
#[derive(Debug, Clone)]
pub struct FieldChange {
    pub fact: FactRecord,
    pub model_id: u32,
    pub format: FieldFormat,
    pub value: Option<FieldValue>,
}

impl FieldChange {
    pub fn key(&self) -> (NodeId, crate::PredId, u32, bool, crate::TimestampNs) {
        (
            self.fact.subject,
            self.fact.predicate,
            self.model_id,
            self.format == FieldFormat::Text,
            self.fact.valid.start(),
        )
    }
}

#[derive(Default, Debug, Clone)]
pub struct MediaBatch {
    /// Explicit node state changes in transaction order. Edge withdrawal alone
    /// never changes node liveness.
    pub nodes: Vec<(NodeId, bool)>,
    pub fields: Vec<FieldChange>,
}

/// Additive media contracts. The unversioned v0.1 types remain exhaustively matchable.
pub mod media_v2;
