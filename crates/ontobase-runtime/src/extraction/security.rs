//! Authorization of derived Stated roots follows the original body version,
//! including its segment ordinal, replacing L0 versions and historical grants.
use super::GRAPH;
use crate::evidence::Evidence;
use ontobase_segment::{search::SnapshotSearch, text::TextAnalyzerRegistry};
use ontobase_traits::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Legacy extraction bodies are media-only. An episode has two projections
/// of the *same version*; disappearance or shortening of either cuts its proof.
pub(crate) async fn source_spans(
    storage: &dyn StorageBackend,
    security: &dyn SecurityEvaluator,
    ctx: &AuthContext,
    media: &SnapshotSearch,
    requested: &BTreeSet<ExtractionSource>,
) -> Result<BTreeMap<ExtractionSource, Vec<ValidInterval>>> {
    source_spans_with(&Evidence::Legacy(storage), security, ctx, media, requested).await
}

async fn source_spans_with(
    reader: &Evidence<'_>,
    security: &dyn SecurityEvaluator,
    ctx: &AuthContext,
    media: &SnapshotSearch,
    requested: &BTreeSet<ExtractionSource>,
) -> Result<BTreeMap<ExtractionSource, Vec<ValidInterval>>> {
    let ids: Vec<_> = requested.iter().map(|s| s.body).collect();
    let descriptors = reader.descriptors(&ctx.snapshot, &ids).await?;
    // Attaching media to a derived Stated ID cannot turn it into a primary
    // Passage witness. Recheck at the read snapshot as origins may change.
    let ancestors = reader.lineage(&ctx.snapshot, &ids).await?;
    if descriptors.len() != ids.len() || ancestors.len() != ids.len() {
        return Err(Error::PermissionDenied);
    }
    let primary: BTreeSet<_> = requested
        .iter()
        .zip(ancestors)
        .filter_map(|(s, ps)| ps.is_empty().then_some(*s))
        .collect();
    let mut episodes = BTreeSet::new();
    for (s, meta) in requested.iter().zip(descriptors) {
        if let Some(bytes) = meta
            && matches!(
                ontobase_memory::tiers::MemoryTier::decode_descriptor(&bytes)?,
                ontobase_memory::tiers::MemoryTier::Episodic { .. }
            )
        {
            episodes.insert(*s);
        }
    }
    let mut graph = BTreeMap::<ExtractionSource, Vec<ValidInterval>>::new();
    if !episodes.is_empty() {
        let ids = episodes.iter().map(|s| s.body).collect::<Vec<_>>();
        let rows = reader.witnesses(&ctx.snapshot, &ids).await?;
        if rows.len() > GRAPH.max_edges {
            return Err(super::invalid(
                "episode authorization",
                "witness budget exceeded",
            ));
        }
        let handles = rows.iter().map(|r| r.handle.clone()).collect::<Vec<_>>();
        let grants = authorized_intervals(security, ctx, &handles).await?;
        for (row, grants) in rows.into_iter().zip(grants) {
            let key = ExtractionSource {
                passage: row.subject,
                body: row.handle.id,
            };
            if row.handle.kind == FactKind::Stated && episodes.contains(&key) {
                graph
                    .entry(key)
                    .or_default()
                    .extend(ValidInterval::intersect_unions(&grants, &[row.valid]));
            }
        }
    }
    let mut spans = BTreeMap::new();
    for (s, ws) in media.source_witnesses(&primary) {
        let mut available = ValidInterval::union(ws.into_iter().map(|r| r.valid).collect());
        if episodes.contains(&s) {
            let rows = ValidInterval::union(graph.remove(&s).unwrap_or_default());
            available = ValidInterval::intersect_unions(&available, &rows);
        }
        if !available.is_empty() {
            spans.insert(s, available);
        }
    }
    Ok(spans)
}

pub fn source_security(
    storage: Arc<dyn StorageBackend>,
    catalog: Arc<dyn CatalogControlPlane>,
    inner: Arc<dyn SecurityEvaluator>,
) -> Arc<dyn SecurityEvaluator> {
    source_security_with_analyzers(
        storage,
        catalog,
        inner,
        Arc::new(TextAnalyzerRegistry::default()),
    )
}

/// Check extraction roots with the same text analyzers used to seal their sources.
pub fn source_security_with_analyzers(
    storage: Arc<dyn StorageBackend>,
    catalog: Arc<dyn CatalogControlPlane>,
    inner: Arc<dyn SecurityEvaluator>,
    analyzers: Arc<TextAnalyzerRegistry>,
) -> Arc<dyn SecurityEvaluator> {
    Arc::new(SourceSecurity {
        storage,
        catalog,
        inner,
        analyzers,
        protected: false,
    })
}
pub(crate) fn protected_source_security_with_analyzers(
    storage: Arc<dyn StorageBackend>,
    catalog: Arc<dyn CatalogControlPlane>,
    inner: Arc<dyn SecurityEvaluator>,
    analyzers: Arc<TextAnalyzerRegistry>,
) -> Arc<dyn SecurityEvaluator> {
    Arc::new(SourceSecurity {
        storage,
        catalog,
        inner,
        analyzers,
        protected: true,
    })
}
struct SourceSecurity {
    storage: Arc<dyn StorageBackend>,
    catalog: Arc<dyn CatalogControlPlane>,
    inner: Arc<dyn SecurityEvaluator>,
    analyzers: Arc<TextAnalyzerRegistry>,
    protected: bool,
}
impl SourceSecurity {
    async fn constrain(
        &self,
        ctx: &AuthContext,
        handles: &[FactHandle],
        mut grants: Vec<Vec<ValidInterval>>,
        depth: usize,
    ) -> Result<Vec<Vec<ValidInterval>>> {
        let indices = handles
            .iter()
            .enumerate()
            .filter(|(i, h)| !grants[*i].is_empty() && h.kind == FactKind::Stated)
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        if indices.is_empty() {
            return Ok(grants);
        }
        let ids = indices.iter().map(|i| handles[*i].id).collect::<Vec<_>>();
        let reader = if self.protected {
            Evidence::V1(self.storage.protected_evidence_v1()?)
        } else {
            Evidence::Legacy(&*self.storage)
        };
        let roots = match reader {
            Evidence::V1(group) => group.checked_lineage(&ctx.snapshot, &ids).await?,
            Evidence::Legacy(_) => reader.lineage(&ctx.snapshot, &ids).await?,
        };
        if roots.len() != indices.len() {
            return Err(Error::PermissionDenied);
        }
        if roots.iter().all(Vec::is_empty) {
            return Ok(grants);
        }
        // Only original Stated media rows qualify as roots. Extraction writes
        // cannot install media, so the graph terminates at this boundary.
        let media = SnapshotSearch::open_with_analyzers(
            &*self.storage,
            &*self.catalog,
            &*self.inner,
            ctx,
            GRAPH,
            self.analyzers.clone(),
        )
        .await?;
        if roots.iter().map(Vec::len).sum::<usize>() > GRAPH.max_edges {
            return Err(super::invalid(
                "extraction authorization",
                "source proof budget exceeded",
            ));
        }
        let requested = roots.iter().flatten().map(|proof| proof.source).collect();
        let cache = source_spans_with(&reader, &*self.inner, ctx, &media, &requested).await?;
        let mut evidence_ids = std::collections::BTreeSet::new();
        let mut work = 0usize;
        for proof in roots.iter().flatten() {
            work = work.saturating_add(proof.evidence.len());
            if work > GRAPH.max_edges {
                return Err(super::invalid(
                    "extraction authorization",
                    "decision proof budget exceeded",
                ));
            }
            evidence_ids.extend(proof.evidence.iter().copied());
        }
        let mut evidence = std::collections::BTreeMap::<FactId, Vec<ValidInterval>>::new();
        if !evidence_ids.is_empty() && depth < 16 {
            let ids = evidence_ids.iter().copied().collect::<Vec<_>>();
            let mut records = reader.witnesses(&ctx.snapshot, &ids).await?;
            records.extend(media.decision_witnesses(&evidence_ids));
            if records.len() > GRAPH.max_edges {
                return Err(super::invalid(
                    "extraction authorization",
                    "decision witnesses exceed budget",
                ));
            }
            let handles = records.iter().map(|r| r.handle.clone()).collect::<Vec<_>>();
            let initial = authorized_intervals(&*self.inner, ctx, &handles).await?;
            let grants = Box::pin(self.constrain(ctx, &handles, initial, depth + 1)).await?;
            for (r, grants) in records.into_iter().zip(grants) {
                evidence
                    .entry(r.handle.id)
                    .or_default()
                    .extend(ValidInterval::intersect_unions(&grants, &[r.valid]));
            }
            for spans in evidence.values_mut() {
                *spans = ValidInterval::union(std::mem::take(spans));
            }
        }
        for (i, supports) in indices.into_iter().zip(roots) {
            if supports.is_empty() {
                continue;
            }
            if handles[i].trust != TrustTier::ExternalUntrusted {
                grants[i].clear();
                continue;
            }
            let mut spans = Vec::new();
            for proof in supports {
                let Some(visible) = cache.get(&proof.source) else {
                    continue;
                };
                let mut allowed = visible.clone();
                for guard in proof.evidence {
                    let Some(ranges) = evidence.get(&guard) else {
                        allowed.clear();
                        break;
                    };
                    allowed = ValidInterval::intersect_unions(&allowed, ranges);
                }
                spans.extend(allowed);
            }
            grants[i] = ValidInterval::intersect_unions(&grants[i], &ValidInterval::union(spans));
        }
        Ok(grants)
    }
}
#[async_trait]
impl SecurityEvaluator for SourceSecurity {
    async fn authorize_rdf_scope(&self, ctx: &AuthContext) -> Result<()> {
        self.inner.authorize_rdf_scope(ctx).await
    }
    async fn disclose_lake_core_schema(&self, ctx: &AuthContext) -> Result<bool> {
        self.inner.disclose_lake_core_schema(ctx).await
    }
    async fn memory_access_domain(&self, ctx: &AuthContext) -> Result<Option<Bytes>> {
        self.inner.memory_access_domain(ctx).await
    }
    async fn authorize_memory_slot(&self, ctx: &AuthContext, slot: MemorySlot) -> Result<()> {
        self.inner.authorize_memory_slot(ctx, slot).await
    }
    async fn filter_facts(
        &self,
        ctx: &AuthContext,
        handles: &[FactHandle],
    ) -> Result<RoaringBitmap> {
        let mask = self.inner.filter_facts(ctx, handles).await?;
        let rows = HistoryGrants::from_mask(
            &mask,
            handles.len(),
            ctx.snapshot
                .valid_at
                .map_or(ValidInterval::ALL, ValidInterval::at),
        )?
        .into_rows(handles.len())?;
        Ok(self
            .constrain(ctx, handles, rows, 0)
            .await?
            .into_iter()
            .enumerate()
            .filter_map(|(i, r)| (!r.is_empty()).then_some(i as u32))
            .collect())
    }
    async fn historical_grants(
        &self,
        ctx: &AuthContext,
        handles: &[FactHandle],
    ) -> Result<HistoryGrants> {
        let rows = self
            .inner
            .historical_grants(ctx, handles)
            .await?
            .into_rows(handles.len())?;
        Ok(HistoryGrants::new(
            self.constrain(ctx, handles, rows, 0).await?,
        ))
    }
    async fn allowed_ordinals(&self, ctx: &AuthContext, s: SegmentId) -> Result<RoaringBitmap> {
        self.inner.allowed_ordinals(ctx, s).await
    }
    async fn authorize_bundle(
        &self,
        ctx: &AuthContext,
        permission: BundlePermission,
    ) -> Result<()> {
        self.inner.authorize_bundle(ctx, permission).await
    }
    async fn authorize_catalog(
        &self,
        ctx: &AuthContext,
        b: &BranchName,
        p: CatalogPermission,
    ) -> Result<()> {
        self.inner.authorize_catalog(ctx, b, p).await
    }
    async fn authorize_grammar(&self, ctx: &AuthContext, c: ConceptId) -> Result<()> {
        self.inner.authorize_grammar(ctx, c).await
    }
    async fn authorize_approval(
        &self,
        a: &AuthContext,
        r: &AuthContext,
        s: &ActionSpec,
    ) -> Result<()> {
        self.inner.authorize_approval(a, r, s).await
    }
    async fn authorize_receipt_read(&self, ctx: &AuthContext, k: &ActionReceiptKey) -> Result<()> {
        self.inner.authorize_receipt_read(ctx, k).await
    }
    async fn authorize_action_effects(
        &self,
        ctx: &AuthContext,
        a: &ActionSpec,
        prior: &[FactRecord],
        new: &[FactChange],
    ) -> Result<()> {
        self.inner
            .authorize_action_effects(ctx, a, prior, new)
            .await
    }
    fn evaluate_action_escalation(&self, a: &ActionSpec, t: TrustTier) -> ActionGateDecision {
        self.inner.evaluate_action_escalation(a, t)
    }
}
