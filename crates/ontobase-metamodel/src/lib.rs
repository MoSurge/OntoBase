#![forbid(unsafe_code)]
//! Immutable ontology definitions, reachability indexes and extraction contracts.

mod vector_slots;
pub use vector_slots::{SlotFormat, SlotMetric, VectorSlotAnchor};

mod export;
mod hierarchy;
pub mod shacl;
pub mod validation;

use ontobase_traits::{
    ConceptId, DecimalScale, ImmutableTBox, PredId, PredicateDefinition, SchemaEpoch, ValueType,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use thiserror::Error;

pub use export::{GrammarFormat, extraction};
pub use hierarchy::{Hierarchy, HierarchyBudget};
pub use shacl::{CBox, Literal, NodeShape, PathStep, PropertyShape};

pub type Result<T> = std::result::Result<T, ModelError>;

#[derive(Debug, Error)]
pub enum ModelError {
    #[error("invalid ontology: {0}")]
    Invalid(String),
    #[error("{0} budget exceeded")]
    Budget(&'static str),
    #[error("ontology JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("cannot project extraction constraint: {0}")]
    Projection(String),
}
impl ModelError {
    pub(crate) fn invalid(msg: impl Into<String>) -> Self {
        Self::Invalid(msg.into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Datatype {
    Node,
    Int64,
    Float64,
    TimestampNs,
    Decimal128 { scale: u8 },
    Bool,
    Utf8,
}

impl Datatype {
    fn catalog(self) -> Result<ValueType> {
        Ok(match self {
            Self::Node => ValueType::Node,
            Self::Int64 => ValueType::Int64,
            Self::Float64 => ValueType::Float64,
            Self::TimestampNs => ValueType::TimestampNs,
            Self::Bool => ValueType::Bool,
            Self::Utf8 => ValueType::Utf8,
            Self::Decimal128 { scale } => ValueType::Decimal128 {
                scale: DecimalScale::new(scale).map_err(|e| ModelError::invalid(e.to_string()))?,
            },
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Property {
    pub name: String,
    pub datatype: Datatype,
    pub domain: Option<u64>,
    pub range: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TBox {
    /// Explicit strong columns for warm/cold projections, independent of datatype declarations.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub core_predicates: BTreeSet<u32>,
    /// Keys are complete big-endian ConceptId words, including the node tag.
    pub classes: BTreeMap<u64, String>,
    pub predicates: BTreeMap<u32, Property>,
    pub subclass: Vec<(u64, u64)>,
    pub equivalent_classes: Vec<(u64, u64)>,
    pub disjoint_classes: Vec<(u64, u64)>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RBox {
    /// Declared object role for versioned individual equality. Omission keeps
    /// the original v1 ontology bytes and program fingerprint stable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_as: Option<u32>,
    pub subproperty: Vec<(u32, u32)>,
    pub equivalent_properties: Vec<(u32, u32)>,
    pub inverses: Vec<(u32, u32)>,
    pub transitive: BTreeSet<u32>,
    pub symmetric: BTreeSet<u32>,
    pub functional: BTreeSet<u32>,
    /// Each head may have multiple ordered role chains.
    pub chains: BTreeMap<u32, Vec<Vec<u32>>>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ABox {
    pub type_predicate: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorKind {
    Dense { dimensions: u32 },
    FullText,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MultimodalAnchor {
    pub owner_class: u64,
    pub predicate: u32,
    pub model: String,
    /// Physical field identifier for catalogs with symbolic model names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_model_id: Option<u32>,
    pub kind: AnchorKind,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    ReadOnly,
    AutoCommit,
    HitlApprovalRequired,
}
impl From<&Risk> for ontobase_traits::ActionRisk {
    fn from(risk: &Risk) -> Self {
        match risk {
            Risk::ReadOnly => Self::ReadOnly,
            Risk::AutoCommit => Self::AutoCommit,
            Risk::HitlApprovalRequired => Self::HitlApprovalRequired,
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActionContract {
    pub name: String,
    pub input_class: u64,
    pub preconditions: Vec<String>,
    pub risk: Risk,
    /// BLAKE3-256 of the deterministic guest module bound to this schema epoch.
    /// Older schemas can still be read, but unbound actions cannot execute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_digest: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire: Option<ActionWire>,
}

/// The field order and encoder belong to this action's versioned module binding.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActionWire {
    pub encoder: ActionEncoder,
    pub fields: Vec<ActionField>,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub enum ActionEncoder {
    #[serde(rename = "ordered-be-v1")]
    OrderedBeV1,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActionField {
    pub name: String,
    pub datatype: Datatype,
}

/// Versioned catalog document. Assertions themselves live in the branch's
/// bitemporal store; the ABox declares the role used for class membership.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OntologyDefinition {
    /// Explicitly managed authoritative timelines in this schema epoch.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub functional_at_time: BTreeSet<u32>,
    /// Separately asserted candidate roles and the authoritative roles they
    /// describe. This annotation never entails a managed assertion.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub observation_of: BTreeMap<u32, u32>,
    /// Removes time decay and cold-eviction eligibility for these predicates.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub immortal: BTreeSet<u32>,
    /// Trusted predicate bindings published with the schema, never supplied by extraction clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extraction: Option<ExtractionMapping>,
    pub format_version: u8,
    pub epoch: u64,
    pub tbox: TBox,
    pub rbox: RBox,
    pub cbox: CBox,
    pub abox: ABox,
    pub anchors: Vec<MultimodalAnchor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vector_slots: Vec<VectorSlotAnchor>,
    pub actions: Vec<ActionContract>,
}

impl Default for OntologyDefinition {
    fn default() -> Self {
        Self {
            extraction: None,
            functional_at_time: BTreeSet::new(),
            observation_of: BTreeMap::new(),
            immortal: BTreeSet::new(),
            format_version: 1,
            epoch: 0,
            tbox: TBox::default(),
            rbox: RBox::default(),
            cbox: CBox::default(),
            abox: ABox::default(),
            anchors: Vec::new(),
            vector_slots: Vec::new(),
            actions: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExtractionMapping {
    pub identity: u32,
    pub source: u32,
    pub witness: u32,
    pub pending: u32,
    pub conflict: u32,
}

pub struct CompiledOntology {
    definition: OntologyDefinition,
    classes: Hierarchy<u64>,
    properties: Hierarchy<u32>,
    patterns: BTreeMap<String, regex::Regex>,
}
impl CompiledOntology {
    pub fn definition(&self) -> &OntologyDefinition {
        &self.definition
    }
    pub fn classes(&self) -> &Hierarchy<u64> {
        &self.classes
    }
    pub fn properties(&self) -> &Hierarchy<u32> {
        &self.properties
    }
    pub(crate) fn pattern(&self, s: &str) -> Option<&regex::Regex> {
        self.patterns.get(s)
    }
}

impl OntologyDefinition {
    pub fn new(epoch: u64, type_predicate: u32) -> Self {
        Self {
            epoch,
            abox: ABox { type_predicate },
            ..Self::default()
        }
    }
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let model: Self = serde_json::from_slice(bytes)?;
        model.version()?;
        Ok(model)
    }
    fn version(&self) -> Result<()> {
        if self.format_version != 1 {
            Err(ModelError::invalid(format!(
                "unknown format version {}",
                self.format_version
            )))
        } else {
            Ok(())
        }
    }
    pub fn immutable_tbox(&self) -> Result<ImmutableTBox> {
        let concepts = self
            .tbox
            .classes
            .iter()
            .map(|(&raw, name)| {
                let id = ConceptId::from_be_bytes(raw.to_be_bytes())
                    .map_err(|e| ModelError::invalid(e.to_string()))?;
                Ok((id, Arc::from(name.as_str())))
            })
            .collect::<Result<Vec<_>>>()?;
        let predicates = self
            .tbox
            .predicates
            .iter()
            .map(|(&id, p)| {
                Ok(PredicateDefinition {
                    id: PredId::new(id),
                    name: Arc::from(p.name.as_str()),
                    value_type: p.datatype.catalog()?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(ImmutableTBox {
            epoch: SchemaEpoch(self.epoch),
            concepts: concepts.into(),
            predicates: predicates.into(),
        })
    }

    pub fn compile(&self, budget: HierarchyBudget) -> Result<CompiledOntology> {
        self.version()?;
        let t = &self.tbox;
        let r = &self.rbox;
        if t.core_predicates
            .iter()
            .any(|p| !t.predicates.contains_key(p))
        {
            return Err(ModelError::invalid("undeclared lake core predicate"));
        }
        if self
            .functional_at_time
            .iter()
            .chain(&self.immortal)
            .any(|p| !t.predicates.contains_key(p))
        {
            return Err(ModelError::invalid("undeclared memory predicate"));
        }
        if let Some(m) = self.extraction {
            let roles = [m.source, m.witness, m.pending, m.conflict];
            let reserved: BTreeSet<_> = roles.into_iter().collect();
            if reserved.len() != roles.len()
                || reserved.contains(&m.identity)
                || reserved.contains(&self.abox.type_predicate)
                || r.same_as
                    .is_some_and(|p| reserved.contains(&p) || p == m.identity)
                || t.predicates.get(&m.identity).map(|p| p.datatype) != Some(Datatype::Utf8)
                || roles
                    .iter()
                    .any(|p| t.predicates.get(p).map(|v| v.datatype) != Some(Datatype::Node))
                || r.subproperty
                    .iter()
                    .chain(&r.equivalent_properties)
                    .chain(&r.inverses)
                    .any(|(p, q)| reserved.contains(p) || reserved.contains(q))
                || r.chains.iter().any(|(p, chains)| {
                    reserved.contains(p) || chains.iter().flatten().any(|q| reserved.contains(q))
                })
                || r.transitive
                    .iter()
                    .chain(&r.symmetric)
                    .chain(&r.functional)
                    .any(|p| reserved.contains(p))
            {
                return Err(ModelError::invalid(
                    "invalid or overlapping extraction predicates",
                ));
            }
        }
        let classes = Hierarchy::build(
            t.classes.keys().copied(),
            &t.subclass,
            &t.equivalent_classes,
            budget,
        )?;
        let properties = Hierarchy::build(
            t.predicates.keys().copied(),
            &r.subproperty,
            &r.equivalent_properties,
            budget,
        )?;
        for (source, target) in &self.observation_of {
            let Some(property) = t.predicates.get(source) else {
                return Err(ModelError::invalid("undeclared observation predicate"));
            };
            if !self.functional_at_time.contains(target)
                || self.functional_at_time.contains(source)
                || t.predicates.get(target).map(|p| p.datatype) != Some(property.datatype)
                || self.functional_at_time.iter().any(|p| {
                    properties.is_subtype(*source, *p) || properties.is_subtype(*p, *source)
                })
                || r.same_as == Some(*source)
                || *source == self.abox.type_predicate
            {
                return Err(ModelError::invalid(
                    "observation role must be independent and match its managed role datatype",
                ));
            }
        }
        for (&raw, name) in &t.classes {
            ConceptId::from_be_bytes(raw.to_be_bytes())
                .map_err(|e| ModelError::invalid(e.to_string()))?;
            if name.is_empty() {
                return Err(ModelError::invalid("empty class name"));
            }
        }
        let mut names = BTreeSet::new();
        for p in t.predicates.values() {
            if p.name.is_empty() || !names.insert(&p.name) {
                return Err(ModelError::invalid("empty or repeated property name"));
            }
            p.datatype.catalog()?;
            if p.domain.is_some_and(|id| !t.classes.contains_key(&id))
                || p.range
                    .is_some_and(|id| !t.classes.contains_key(&id) || p.datatype != Datatype::Node)
            {
                return Err(ModelError::invalid("invalid property domain or range"));
            }
        }
        if t.predicates
            .get(&self.abox.type_predicate)
            .is_some_and(|p| p.datatype != Datatype::Node)
        {
            return Err(ModelError::invalid(
                "ABox type predicate must have node values",
            ));
        }
        for &(a, b) in &t.disjoint_classes {
            if !t.classes.contains_key(&a)
                || !t.classes.contains_key(&b)
                || classes.equivalent(a, b)
            {
                return Err(ModelError::invalid("invalid disjoint classes"));
            }
        }
        let object = |id: &u32| {
            t.predicates
                .get(id)
                .is_some_and(|p| p.datatype == Datatype::Node)
        };
        if r.same_as
            .is_some_and(|p| p == self.abox.type_predicate || !object(&p))
            || r.transitive.iter().chain(&r.symmetric).any(|p| !object(p))
            || r.functional.iter().any(|p| !t.predicates.contains_key(p))
            || r.inverses.iter().any(|(a, b)| !object(a) || !object(b))
            || r.chains.iter().any(|(p, chains)| {
                !object(p)
                    || chains
                        .iter()
                        .any(|path| path.is_empty() || !path.iter().all(object))
            })
        {
            return Err(ModelError::invalid("invalid role characteristic or chain"));
        }
        self.cbox.check(t).map_err(ModelError::Invalid)?;
        let patterns = self.cbox.patterns().map_err(ModelError::Invalid)?;
        for a in &self.anchors {
            if !t.classes.contains_key(&a.owner_class)
                || !t.predicates.contains_key(&a.predicate)
                || a.model.is_empty()
                || matches!(a.kind, AnchorKind::Dense { dimensions: 0 })
            {
                return Err(ModelError::invalid("invalid multimodal anchor"));
            }
        }
        vector_slots::validate(self)?;
        let shape_ids: BTreeSet<_> = self.cbox.shapes.iter().map(|s| s.id.as_str()).collect();
        let mut actions = BTreeSet::new();
        for a in &self.actions {
            if let Some(wire) = &a.wire {
                let mut names = BTreeSet::new();
                if a.module_digest.is_none()
                    || wire.fields.len() > 128
                    || wire.fields.iter().any(|field| {
                        field.name.is_empty()
                            || field.name.len() > 256
                            || field.datatype.catalog().is_err()
                            || !names.insert(&field.name)
                    })
                {
                    return Err(ModelError::invalid("invalid action wire binding"));
                }
            }
            if a.name.is_empty()
                || !actions.insert(&a.name)
                || !t.classes.contains_key(&a.input_class)
                || a.preconditions
                    .iter()
                    .any(|s| !shape_ids.contains(s.as_str()))
            {
                return Err(ModelError::invalid("invalid action contract"));
            }
        }
        Ok(CompiledOntology {
            definition: self.clone(),
            classes,
            properties,
            patterns,
        })
    }
}
