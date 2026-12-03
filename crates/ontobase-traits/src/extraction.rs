use crate::{ActionCommit, FactId, NodeId, WriteLease};
use std::collections::BTreeMap;

/// Exact version of the accepted Passage body. No plaintext or reader authorization is cached.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ExtractionSource {
    pub passage: NodeId,
    pub body: FactId,
}

/// Decision evidence forms a conjunction; independent source supports form a union.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ExtractionSupport {
    pub source: ExtractionSource,
    pub evidence: Vec<FactId>,
}

#[derive(Clone, Debug)]
pub struct ExtractionCommit {
    pub action: ActionCommit,
    pub lease: WriteLease,
    pub texts: BTreeMap<u64, String>,
    pub origins: BTreeMap<FactId, ExtractionSupport>,
}
