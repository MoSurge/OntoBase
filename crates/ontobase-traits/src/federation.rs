use std::sync::Arc;

use crate::{Result, ValueType, async_trait};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VirtualMappingId(pub Arc<str>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnMeta {
    pub name: Arc<str>,
    pub value_type: ValueType,
    pub nullable: bool,
}

/// A native descriptor consumed by the query-layer adapter for `provider`.
/// The adapter interprets the provider-scoped resource key and ordered column metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableHandle {
    pub mapping: VirtualMappingId,
    pub provider: Arc<str>,
    pub resource: Arc<str>,
    pub columns: Arc<[ColumnMeta]>,
}

#[async_trait]
pub trait FederationProvider: Send + Sync {
    async fn resolve_table_provider(&self, mapping: &VirtualMappingId) -> Result<TableHandle>;
}
