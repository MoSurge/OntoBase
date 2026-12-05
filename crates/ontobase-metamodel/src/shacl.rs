//! The supported SHACL Core vocabulary for a compiled ontology. IDs in the
//! schema document use the canonical integer representation of their typed IDs.
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

use ontobase_id::{Decimal128, NodeId};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::{Datatype, TBox};

pub type Violation = ontobase_traits::ConstraintViolation;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CBox {
    pub shapes: Vec<NodeShape>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NodeShape {
    pub id: String,
    pub target_classes: Vec<u64>,
    pub target_nodes: Vec<u64>,
    pub closed: bool,
    pub ignored_predicates: Vec<u32>,
    pub properties: Vec<PropertyShape>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PathStep {
    Forward(u32),
    Inverse(u32),
}

impl PathStep {
    pub(crate) fn predicate(self) -> u32 {
        match self {
            Self::Forward(id) | Self::Inverse(id) => id,
        }
    }
    pub(crate) fn reverse(self) -> Self {
        match self {
            Self::Forward(id) => Self::Inverse(id),
            Self::Inverse(id) => Self::Forward(id),
        }
    }
    pub(crate) fn label(self) -> String {
        match self {
            Self::Forward(id) => id.to_string(),
            Self::Inverse(id) => format!("^{id}"),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PropertyShape {
    pub path: Vec<PathStep>,
    pub min_count: Option<u32>,
    pub max_count: Option<u32>,
    pub datatype: Option<Datatype>,
    pub class: Option<u64>,
    pub min_inclusive: Option<Literal>,
    pub max_inclusive: Option<Literal>,
    pub allowed_values: Option<Vec<Literal>>,
    pub pattern: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Literal {
    Node(u64),
    Int64(i64),
    Float64(f64),
    TimestampNs(i64),
    /// Canonical base-10 coefficient at the terminal predicate's fixed scale.
    Decimal128(String),
    Bool(bool),
    Utf8(String),
}

impl Literal {
    pub(crate) fn check(&self) -> Result<(), String> {
        match self {
            Self::Node(id) => NodeId::from_be_bytes(id.to_be_bytes())
                .map(|_| ())
                .map_err(|e| e.to_string()),
            Self::Float64(f) if !f.is_finite() => Err("schema float literal must be finite".into()),
            Self::Decimal128(s) => {
                let value = s
                    .parse::<i128>()
                    .map_err(|_| "invalid Decimal128 coefficient")?;
                if value.to_string() != *s
                    || value.unsigned_abs() > Decimal128::MAX_COEFFICIENT as u128
                {
                    return Err("decimal coefficient must be canonical and fit 38 digits".into());
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    /// SHACL bounds require comparable operands; a type mismatch fails the constraint.
    pub(crate) fn compare(&self, other: &Self) -> Option<Ordering> {
        match (self, other) {
            (Self::Int64(a), Self::Int64(b)) | (Self::TimestampNs(a), Self::TimestampNs(b)) => {
                Some(a.cmp(b))
            }
            (Self::Float64(a), Self::Float64(b)) => a.partial_cmp(b),
            (Self::Utf8(a), Self::Utf8(b)) => Some(a.cmp(b)),
            (Self::Decimal128(a), Self::Decimal128(b)) => {
                Some(a.parse::<i128>().ok()?.cmp(&b.parse::<i128>().ok()?))
            }
            _ => None,
        }
    }
}

impl CBox {
    pub fn check(&self, tbox: &TBox) -> Result<(), String> {
        let mut ids = BTreeSet::new();
        for shape in &self.shapes {
            if shape.id.is_empty() || !ids.insert(&shape.id) {
                return Err("shape IDs must be nonempty and unique".into());
            }
            for &node in &shape.target_nodes {
                NodeId::from_be_bytes(node.to_be_bytes()).map_err(|e| e.to_string())?;
            }
            if shape
                .target_classes
                .iter()
                .any(|class| !tbox.classes.contains_key(class))
            {
                return Err(format!("unknown target class in shape {}", shape.id));
            }
            for id in &shape.ignored_predicates {
                if !tbox.predicates.contains_key(id) {
                    return Err(format!("unknown ignored predicate {id}"));
                }
            }
            for prop in &shape.properties {
                if prop.path.is_empty()
                    || prop
                        .path
                        .iter()
                        .any(|step| !tbox.predicates.contains_key(&step.predicate()))
                {
                    return Err(format!(
                        "empty path or unknown predicate in shape {}",
                        shape.id
                    ));
                }
                if let (Some(lo), Some(hi)) = (prop.min_count, prop.max_count)
                    && lo > hi
                {
                    return Err("minCount exceeds maxCount".into());
                }
                if prop.class.is_some_and(|c| !tbox.classes.contains_key(&c)) {
                    return Err("unknown sh:class".into());
                }
                if let Some(Datatype::Decimal128 { scale }) = prop.datatype
                    && scale > 38
                {
                    return Err("invalid Decimal128 scale".into());
                }
                for value in prop.min_inclusive.iter().chain(&prop.max_inclusive) {
                    value.check()?;
                    if value.compare(value).is_none() {
                        return Err("invalid SHACL bound".into());
                    }
                }
                if let (Some(lo), Some(hi)) = (&prop.min_inclusive, &prop.max_inclusive)
                    && !lo.compare(hi).is_some_and(|order| order.is_le())
                {
                    return Err("incompatible or reversed SHACL bounds".into());
                }
                for value in prop.allowed_values.iter().flatten() {
                    value.check()?;
                }
            }
        }
        Ok(())
    }
    pub(crate) fn patterns(&self) -> Result<BTreeMap<String, Regex>, String> {
        let mut patterns = BTreeMap::new();
        for source in self
            .shapes
            .iter()
            .flat_map(|shape| &shape.properties)
            .filter_map(|p| p.pattern.as_ref())
        {
            if !patterns.contains_key(source) {
                patterns.insert(
                    source.clone(),
                    Regex::new(source).map_err(|e| e.to_string())?,
                );
            }
        }
        Ok(patterns)
    }
}
