//! Immutable catalog bindings for model-specific vector fields. Old dense and
//! text anchors retain their wire representation when no extended slots exist.
use super::{AnchorKind, ModelError, OntologyDefinition, Result};
use ontobase_traits::media_v2::{FieldFormat, Modality, VectorMetric};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotMetric {
    SquaredL2,
    Cosine,
    InnerProduct,
    Hamming,
    Tanimoto,
}

impl From<SlotMetric> for VectorMetric {
    fn from(metric: SlotMetric) -> Self {
        match metric {
            SlotMetric::SquaredL2 => Self::SquaredL2,
            SlotMetric::Cosine => Self::Cosine,
            SlotMetric::InnerProduct => Self::InnerProduct,
            SlotMetric::Hamming => Self::Hamming,
            SlotMetric::Tanimoto => Self::Tanimoto,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SlotFormat {
    Dense {
        dimensions: u32,
        bit_width: u8,
        metric: SlotMetric,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mrl_prefix: Option<u32>,
    },
    MultiVector {
        token_dim: u32,
        metric: SlotMetric,
    },
    Binary {
        bits: u32,
        metric: SlotMetric,
    },
}

impl SlotFormat {
    pub fn physical(self) -> Result<FieldFormat> {
        let dimensions = 1..=65536;
        match self {
            Self::Dense {
                dimensions: dim,
                bit_width,
                metric,
                mrl_prefix,
            } if dimensions.contains(&dim)
                && (1..=9).contains(&bit_width)
                && matches!(
                    metric,
                    SlotMetric::SquaredL2 | SlotMetric::Cosine | SlotMetric::InnerProduct
                ) =>
            {
                let metric = metric.into();
                match mrl_prefix {
                    Some(prefix_dim) if (1..=dim).contains(&prefix_dim) => {
                        Ok(FieldFormat::Matryoshka {
                            dim,
                            prefix_dim,
                            bit_width,
                            metric,
                        })
                    }
                    None => Ok(FieldFormat::Dense {
                        dim,
                        bit_width,
                        metric,
                    }),
                    _ => Err(ModelError::invalid("invalid MRL prefix")),
                }
            }
            Self::MultiVector { token_dim, metric }
                if dimensions.contains(&token_dim)
                    && matches!(metric, SlotMetric::InnerProduct | SlotMetric::Cosine) =>
            {
                Ok(FieldFormat::MultiVector {
                    token_dim,
                    metric: metric.into(),
                })
            }
            Self::Binary { bits, metric }
                if dimensions.contains(&bits)
                    && matches!(metric, SlotMetric::Hamming | SlotMetric::Tanimoto) =>
            {
                Ok(FieldFormat::Binary {
                    bits,
                    metric: metric.into(),
                })
            }
            _ => Err(ModelError::invalid(
                "invalid vector slot metric or dimensions",
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VectorSlotAnchor {
    pub owner_class: u64,
    pub predicate: u32,
    pub model: String,
    pub physical_model_id: u32,
    pub format: SlotFormat,
}

pub(crate) fn validate(model: &OntologyDefinition) -> Result<()> {
    let mut names = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for anchor in &model.anchors {
        let modality = match anchor.kind {
            AnchorKind::Dense { .. } => Modality::Dense,
            AnchorKind::FullText => Modality::Text,
        };
        names.insert((anchor.predicate, anchor.model.as_str(), modality));
        if let Some(id) = anchor
            .physical_model_id
            .or_else(|| anchor.model.parse().ok())
        {
            ids.insert((anchor.predicate, id, modality));
        }
    }
    for slot in &model.vector_slots {
        let kind = slot.format.physical()?.modality();
        if !model.tbox.classes.contains_key(&slot.owner_class)
            || !model.tbox.predicates.contains_key(&slot.predicate)
            || slot.model.is_empty()
            || slot.model.len() > 256
            || !names.insert((slot.predicate, slot.model.as_str(), kind))
            || !ids.insert((slot.predicate, slot.physical_model_id, kind))
        {
            return Err(ModelError::invalid(
                "invalid or ambiguous vector slot binding",
            ));
        }
    }
    Ok(())
}
