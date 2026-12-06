//! The caller's interface determines its reader. The v0.3 path has no
//! conversion from missing evidence to the v0.2 trusted-backend contract.
use ontobase_traits::*;

pub(crate) enum Evidence<'a> {
    V1(&'a dyn ProtectedEvidenceV1),
    Legacy(&'a dyn StorageBackend),
}

impl<'a> Evidence<'a> {
    pub(crate) async fn lineage(
        &self,
        view: &SnapshotView,
        ids: &[FactId],
    ) -> Result<Vec<Vec<ExtractionSupport>>> {
        match self {
            Self::V1(group) => group.lineage(view, ids).await,
            Self::Legacy(store) => store.extraction_supports(view, ids).await,
        }
    }

    pub(crate) async fn descriptors(
        &self,
        view: &SnapshotView,
        ids: &[FactId],
    ) -> Result<Vec<Option<Bytes>>> {
        match self {
            Self::V1(group) => group.descriptors(view, ids).await,
            Self::Legacy(store) => store.memory_descriptors(view, ids).await,
        }
    }

    pub(crate) async fn witnesses(
        &self,
        view: &SnapshotView,
        ids: &[FactId],
    ) -> Result<Vec<FactRecord>> {
        match self {
            Self::V1(group) => group.witnesses(view, ids).await,
            Self::Legacy(store) => store.decision_facts(view, ids).await,
        }
    }
}
