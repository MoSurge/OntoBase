use crate::{BranchName, Error, NodeId, PredId, Result, TimestampNs};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum VectorMetric {
    SquaredL2,
    Cosine,
    InnerProduct,
    Hamming,
    Tanimoto,
}

impl VectorMetric {
    /// Hot witness and OSEG v1 have distinct legacy assignments.
    pub const fn witness_tag(self) -> u8 {
        match self {
            Self::SquaredL2 => 0,
            Self::Cosine => 1,
            Self::InnerProduct => 2,
            Self::Hamming => 3,
            Self::Tanimoto => 4,
        }
    }
    pub const fn oseg_v1_tag(self) -> Result<u8> {
        match self {
            Self::SquaredL2 => Ok(1),
            _ => Err(Error::Unsupported {
                operation: "OSEG v1 metric",
            }),
        }
    }
}
impl From<super::VectorMetric> for VectorMetric {
    fn from(metric: super::VectorMetric) -> Self {
        match metric {
            super::VectorMetric::SquaredL2 => Self::SquaredL2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Modality {
    Dense,
    Text,
    MultiVector,
    Binary,
}
impl Modality {
    pub const fn witness_tag(self) -> u8 {
        match self {
            Self::Dense => 1,
            Self::Text => 2,
            Self::MultiVector => 3,
            Self::Binary => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FieldFormat {
    Text,
    Dense {
        dim: u32,
        bit_width: u8,
        metric: VectorMetric,
    },
    /// A catalog-declared Matryoshka model. Original values retain all `dim`
    /// coordinates. Only coarse routing and quantization use `prefix_dim`.
    Matryoshka {
        dim: u32,
        prefix_dim: u32,
        bit_width: u8,
        metric: VectorMetric,
    },
    MultiVector {
        token_dim: u32,
        metric: VectorMetric,
    },
    Binary {
        bits: u32,
        metric: VectorMetric,
    },
}
impl FieldFormat {
    pub const fn modality(self) -> Modality {
        match self {
            Self::Text => Modality::Text,
            Self::Dense { .. } | Self::Matryoshka { .. } => Modality::Dense,
            Self::MultiVector { .. } => Modality::MultiVector,
            Self::Binary { .. } => Modality::Binary,
        }
    }
}
impl From<super::FieldFormat> for FieldFormat {
    fn from(f: super::FieldFormat) -> Self {
        match f {
            super::FieldFormat::Text => Self::Text,
            super::FieldFormat::Dense {
                dim,
                bit_width,
                metric,
            } => Self::Dense {
                dim,
                bit_width,
                metric: metric.into(),
            },
        }
    }
}
impl TryFrom<FieldFormat> for super::FieldFormat {
    type Error = Error;
    fn try_from(f: FieldFormat) -> Result<Self> {
        match f {
            FieldFormat::Text => Ok(Self::Text),
            FieldFormat::Dense {
                dim,
                bit_width,
                metric: VectorMetric::SquaredL2,
            } if (1..=4).contains(&bit_width) => Ok(Self::Dense {
                dim,
                bit_width,
                metric: super::VectorMetric::SquaredL2,
            }),
            _ => Err(Error::Unsupported {
                operation: "extended media storage",
            }),
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum FieldValue {
    Dense(Arc<[f32]>),
    Text(Arc<str>),
    MultiVector(Arc<[Arc<[f32]>]>),
    Binary(Arc<[u8]>),
}
impl From<super::FieldValue> for FieldValue {
    fn from(v: super::FieldValue) -> Self {
        match v {
            super::FieldValue::Text(v) => Self::Text(v),
            super::FieldValue::Dense(v) => Self::Dense(v),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FieldChange {
    pub fact: crate::FactRecord,
    pub model_id: u32,
    pub format: FieldFormat,
    pub value: Option<FieldValue>,
}
impl From<super::FieldChange> for FieldChange {
    fn from(c: super::FieldChange) -> Self {
        Self {
            fact: c.fact,
            model_id: c.model_id,
            format: c.format.into(),
            value: c.value.map(Into::into),
        }
    }
}
impl TryFrom<FieldChange> for super::FieldChange {
    type Error = Error;
    fn try_from(c: FieldChange) -> Result<Self> {
        let format = c.format.try_into()?;
        let value = match (format, c.value) {
            (_, None) => None,
            (super::FieldFormat::Dense { .. }, Some(FieldValue::Dense(v))) => {
                Some(super::FieldValue::Dense(v))
            }
            (super::FieldFormat::Text, Some(FieldValue::Text(v))) => {
                Some(super::FieldValue::Text(v))
            }
            _ => {
                return Err(Error::InvalidInput {
                    field: "media value",
                    reason: "value does not match field format".into(),
                });
            }
        };
        Ok(Self {
            fact: c.fact,
            model_id: c.model_id,
            format,
            value,
        })
    }
}

#[derive(Default, Debug, Clone)]
pub struct MediaBatch {
    pub nodes: Vec<(NodeId, bool)>,
    pub fields: Vec<FieldChange>,
}
impl From<super::MediaBatch> for MediaBatch {
    fn from(batch: super::MediaBatch) -> Self {
        Self {
            nodes: batch.nodes,
            fields: batch.fields.into_iter().map(Into::into).collect(),
        }
    }
}

/// Segment and journal keys are already scoped by tenant and branch identity.
pub type ScopedFieldKey = (NodeId, PredId, u32, Modality, TimestampNs);

impl FieldChange {
    pub fn scoped_key(&self) -> ScopedFieldKey {
        (
            self.fact.subject,
            self.fact.predicate,
            self.model_id,
            self.format.modality(),
            self.fact.valid.start(),
        )
    }
    pub fn key(&self, branch: BranchName) -> FieldKey {
        FieldKey {
            branch,
            subject: self.fact.subject,
            predicate: self.fact.predicate,
            model_id: self.model_id,
            modality: self.format.modality(),
            valid_start: self.fact.valid.start(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldKey {
    pub branch: BranchName,
    pub subject: NodeId,
    pub predicate: PredId,
    pub model_id: u32,
    pub modality: Modality,
    pub valid_start: TimestampNs,
}
impl FieldKey {
    pub fn from_legacy(branch: BranchName, change: &super::FieldChange) -> Self {
        Self {
            branch,
            subject: change.fact.subject,
            predicate: change.fact.predicate,
            model_id: change.model_id,
            modality: FieldFormat::from(change.format).modality(),
            valid_start: change.fact.valid.start(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_assignments_are_context_specific_and_reserved_formats_fail_closed() {
        let old = crate::FieldFormat::Dense {
            dim: 128,
            bit_width: 4,
            metric: crate::VectorMetric::SquaredL2,
        };
        assert_eq!(
            crate::FieldFormat::try_from(FieldFormat::from(old)).unwrap(),
            old
        );
        assert_eq!(
            [
                Modality::Dense.witness_tag(),
                Modality::Text.witness_tag(),
                Modality::MultiVector.witness_tag(),
                Modality::Binary.witness_tag()
            ],
            [1, 2, 3, 4]
        );
        assert_eq!(
            (
                VectorMetric::SquaredL2.witness_tag(),
                VectorMetric::SquaredL2.oseg_v1_tag().unwrap()
            ),
            (0, 1)
        );
        assert!(VectorMetric::Tanimoto.oseg_v1_tag().is_err());
        assert!(
            crate::FieldFormat::try_from(FieldFormat::Binary {
                bits: 256,
                metric: VectorMetric::Hamming
            })
            .is_err()
        );
    }
}
