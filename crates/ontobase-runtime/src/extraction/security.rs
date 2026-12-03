//! Authorization of derived Stated roots follows the original body version,
//! including its segment ordinal, replacing L0 versions and historical grants.
use super::GRAPH;
use ontobase_segment::search::SnapshotSearch;
use ontobase_traits::*;
use std::sync::Arc;

pub fn source_security(
    storage: Arc<dyn StorageBackend>,
    catalog: Arc<dyn CatalogControlPlane>,
    inner: Arc<dyn SecurityEvaluator>,
) -> Arc<dyn SecurityEvaluator> {
    Arc::new(SourceSecurity {
        storage,
        catalog,
        inner,
    })
}
struct SourceSecurity {
    storage: Arc<dyn StorageBackend>,
    catalog: Arc<dyn CatalogControlPlane>,
    inner: Arc<dyn SecurityEvaluator>,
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
        let roots = self
            .storage
            .extraction_supports(&ctx.snapshot, &ids)
            .await?;
        if roots.len() != indices.len() {
            return Err(Error::PermissionDenied);
        }
        if roots.iter().all(Vec::is_empty) {
            return Ok(grants);
        }
        // Only original Stated media rows qualify as roots. Extraction writes
        // cannot install media, so the graph terminates at this boundary.
        let media =
            SnapshotSearch::open(&*self.storage, &*self.catalog, &*self.inner, ctx, GRAPH).await?;
        if roots.iter().map(Vec::len).sum::<usize>() > GRAPH.max_edges {
            return Err(super::invalid(
                "extraction authorization",
                "source proof budget exceeded",
            ));
        }
        let requested = roots.iter().flatten().map(|proof| proof.source).collect();
        let cache = media.source_witnesses(&requested);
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
            let mut records = self.storage.decision_facts(&ctx.snapshot, &ids).await?;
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
                let mut allowed = ValidInterval::union(visible.iter().map(|w| w.valid).collect());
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
