//! Application-independent identities and bounded inputs for the three memory tiers.
use ontobase_traits::*;
use std::sync::Arc;
fn invalid(field: &'static str, text: impl ToString) -> Error {
    Error::InvalidInput {
        field,
        reason: text.to_string(),
    }
}
#[derive(Clone, Debug)]
pub struct EpisodeLink {
    pub predicate: PredId,
    pub entity: NodeId,
    /// Authorized Stated evidence identifying the linked entity.
    pub witness: FactId,
}
pub struct Episode {
    pub generation: u64,
    pub schema: SchemaEpoch,
    pub session: Arc<str>,
    pub event: Arc<str>,
    pub valid: ValidInterval,
    pub body_predicate: PredId,
    pub model_id: u32,
    pub text: Arc<str>,
    pub links: Vec<EpisodeLink>,
    pub policy_tags: Arc<PolicyTagSet>,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MemoryTier {
    Episodic {
        model_id: u32,
    },
    Semantic,
    /// A passive catalog reference. Retrieval grants no permission to invoke it.
    Procedural {
        template_version: u64,
        catalog_object: Arc<str>,
    },
}
impl MemoryTier {
    pub fn encode(&self) -> Result<Bytes> {
        Ok(match self {
            Self::Episodic { model_id } => {
                Bytes::from([&[1][..], &model_id.to_be_bytes()].concat())
            }
            Self::Semantic => Bytes::from_static(b"\x02"),
            Self::Procedural {
                template_version,
                catalog_object,
            } => {
                if *template_version == 0
                    || catalog_object.is_empty()
                    || catalog_object.len() > 1024
                {
                    return Err(invalid("template", "invalid catalog reference or version"));
                }
                Bytes::from(
                    [
                        &[3][..],
                        &template_version.to_be_bytes(),
                        catalog_object.as_bytes(),
                    ]
                    .concat(),
                )
            }
        })
    }
    /// A persisted episode descriptor additionally carries its exact media model.
    pub fn decode_descriptor(bytes: &[u8]) -> Result<Self> {
        match bytes {
            [1, a, b, c, d] => Ok(Self::Episodic {
                model_id: u32::from_be_bytes([*a, *b, *c, *d]),
            }),
            [2] => Ok(Self::Semantic),
            [3, rest @ ..] => {
                let (v, name) = rest
                    .split_first_chunk::<8>()
                    .ok_or_else(|| invalid("template", "invalid metadata"))?;
                let name = std::str::from_utf8(name).map_err(|e| invalid("template", e))?;
                let tier = Self::Procedural {
                    template_version: u64::from_be_bytes(*v),
                    catalog_object: name.into(),
                };
                tier.encode()?;
                Ok(tier)
            }
            _ => Err(invalid("memory tier", "invalid metadata")),
        }
    }
}
#[derive(Clone)]
pub struct Consolidation {
    pub generation: u64,
    pub schema: SchemaEpoch,
    pub source_epoch: CommitEpoch,
    pub key: Arc<str>,
    pub version: u64,
    pub tier: MemoryTier,
    pub subject: NodeId,
    pub class: ConceptId,
    pub predicate: PredId,
    /// A complete object accepted by the pinned class's extraction grammar.
    /// The selected predicate must have exactly one decoded value.
    pub document: Bytes,
    pub valid: ValidInterval,
    pub policy_tags: Arc<PolicyTagSet>,
    pub origins: Vec<ExtractionSupport>,
}
