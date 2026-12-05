use crate::*;
use std::{collections::BTreeMap, sync::Arc};

/// Address of a frozen, caller-scoped three-table projection. Physical locators stay in storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LakePublication {
    pub source: BranchVersion,
    pub snapshots: LakeSnapshots,
    pub root: [u8; 32],
}

/// A physical assertion or conclusion restricted to one interval of authorization.
#[derive(Debug, Clone)]
pub struct LakeFact {
    pub fact: FactRecord,
    pub proofs: Vec<LakeProof>,
}

/// Independent elementary proofs are preserved even when their leaf sets coincide.
#[derive(Debug, Clone)]
pub struct LakeProof {
    pub rules: Vec<Arc<str>>,
    pub leaves: Vec<FactId>,
    pub scores: ExactScores,
    pub trust: TrustTier,
}

#[derive(Debug, Clone)]
pub struct LakeProjection {
    pub control: ActionControl,
    pub source: BranchVersion,
    pub domain: [u8; 32],
    pub rules: [u8; 32],
    pub facts: Vec<LakeFact>,
    /// Only dictionaries and types referenced by visible data may appear in the projection.
    pub strings: BTreeMap<u64, String>,
    pub columns: BTreeMap<PredId, ValueType>,
    pub core: std::collections::BTreeSet<PredId>,
    pub max_bytes: usize,
}
/// A portable directory uses archive-relative mounts. A trusted local exporter can
/// request standard immutable references rooted at its final file URI.
#[derive(Debug, Clone)]
pub enum LakeLayout {
    Portable,
    LocalFileUri(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LakeFile {
    pub name: String,
    pub digest: [u8; 32],
    pub length: u64,
}

#[async_trait]
pub trait LakeReader: Send + Sync {
    fn publication(&self) -> &LakePublication;
    fn files(&self) -> &[LakeFile];
    async fn read(&self, digest: [u8; 32], offset: u64, length: u32) -> Result<Bytes>;
}
