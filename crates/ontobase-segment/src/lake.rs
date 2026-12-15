//! Optional immutable archive capability on an existing catalog plugin.
//! The host owns authorization and lifetime. Only the backend knows the
//! physical layout, key codec and integrity rules for its field indexes.
#![forbid(unsafe_code)]

use ontobase_traits::{
    BranchVersion, BundleLimits, CatalogControlPlane, LakeReader, Result, async_trait,
};
use std::sync::Arc;

/// A verified immutable file set. A missing optional hint must return true.
/// This is a backend capability, never a client-facing authorization token.
pub trait LakeArchiveIndex: LakeReader {
    type Value: Sync;

    fn might_match(
        &self,
        table: &str,
        field: i32,
        overflow_predicate: Option<u32>,
        value: &Self::Value,
    ) -> Result<bool>;
}

/// Additive extension, deliberately separate from the frozen catalog trait.
#[async_trait]
pub trait LakeArchiveProvider: CatalogControlPlane {
    type Value: Sync;

    /// Check the full content root, domain, three tables and their references
    /// once. Retain only bounded immutable bytes; never re-open mutable paths.
    async fn verified_archive(
        &self,
        source: &BranchVersion,
        domain: [u8; 32],
        limits: BundleLimits,
    ) -> Result<Arc<dyn LakeArchiveIndex<Value = Self::Value>>>;
}
