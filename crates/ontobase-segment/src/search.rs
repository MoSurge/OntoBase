//! Snapshot-pinned search over sealed fields and the branch's committed L0.
use crate::{
    SegmentReader, backend, corrupt, graph::GraphBudget, invalid, search_fields::StoredFields,
    text, vector,
};
use media_v2::{FieldChange, FieldFormat, FieldValue, Modality, VectorMetric};
use ontobase_traits::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use vector::v3;

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub fact: FactRecord,
    pub model_id: u32,
    /// Exact score in the selected vector metric, or global BM25 for text.
    pub score: f64,
}
struct Part {
    fields: SearchFields,
    slots: Option<v3::SlotIndex>,
    vectors: Option<vector::VectorIndex>,
    text: Option<text::TextIndex>,
    vector_mask: BTreeMap<SlotKey, RoaringBitmap>,
    text_mask: RoaringBitmap,
}
pub struct SnapshotSearch {
    pub snapshot: SnapshotView,
    analyzers: Arc<text::TextAnalyzerRegistry>,
    parts: Vec<Part>,
    hot: Vec<FieldChange>,
    visible: HitIntervals,
}

mod slots;
#[cfg(test)]
mod text_tests;

type SlotKey = (PredId, u32, Modality);
type FieldKey = (NodeId, PredId, u32, Modality, TimestampNs);

fn field_key(f: &FieldChange) -> FieldKey {
    (
        f.fact.subject,
        f.fact.predicate,
        f.model_id,
        f.format.modality(),
        f.fact.valid.start(),
    )
}
struct SearchFields {
    vectors: BTreeMap<SlotKey, Vec<FieldChange>>,
    texts: Vec<FieldChange>,
}
impl SearchFields {
    fn open(
        stored: StoredFields,
        slots: Option<&v3::SlotIndex>,
        reader: &SegmentReader<'_>,
        remaining: usize,
    ) -> Result<Self> {
        let mut vectors = BTreeMap::new();
        let texts: Vec<_> = stored.texts.into_iter().map(Into::into).collect();
        let mut count = texts.len();
        limit(count, remaining)?;
        for ((predicate, model), group) in stored.vectors {
            count = count.saturating_add(group.len());
            limit(count, remaining)?;
            vectors.insert(
                (predicate, model, Modality::Dense),
                group.into_iter().map(Into::into).collect(),
            );
        }
        if let Some(index) = slots {
            for slot in index.fields() {
                count = count.saturating_add(slot.rows());
                limit(count, remaining)?;
                let mut rows = Vec::with_capacity(slot.rows());
                for i in 0..slot.rows() as u32 {
                    let witness = slot.witness(i).map_err(physical)?;
                    let (ordinal, start) = slot.identity(i).map_err(physical)?;
                    if reader.node(ordinal).map_err(physical)? != witness.fact.subject
                        || start != witness.fact.valid.start()
                    {
                        return Err(corrupt("vector witness identity"));
                    }
                    rows.push(witness);
                }
                let key = (
                    slot.spec.predicate,
                    slot.spec.model_id,
                    slot.spec.format.modality(),
                );
                if vectors.insert(key, rows).is_some() {
                    return Err(corrupt("duplicate physical vector slot"));
                }
            }
        }
        Ok(Self { vectors, texts })
    }
}
enum HitIntervals {
    Point(TimestampNs),
    // Only partially authorized fields require a separate interval list.
    History(BTreeMap<FieldKey, Vec<ValidInterval>>),
}
impl HitIntervals {
    async fn mask(
        &mut self,
        security: &dyn SecurityEvaluator,
        ctx: &AuthContext,
        fields: &[&FieldChange],
        maximum: usize,
    ) -> Result<RoaringBitmap> {
        let handles = fields
            .iter()
            .map(|f| f.fact.handle.clone())
            .collect::<Vec<_>>();
        let Self::History(partial) = self else {
            let mask = security.filter_facts(ctx, &handles).await?;
            if mask.max().is_some_and(|i| i as usize >= fields.len()) {
                return Err(Error::PermissionDenied);
            }
            return Ok(mask);
        };
        let grants = security
            .historical_grants(ctx, &handles)
            .await?
            .into_rows(handles.len())?;
        let mut mask = RoaringBitmap::new();
        let mut fragments = 0usize;
        for (i, (field, ranges)) in fields.iter().zip(grants).enumerate() {
            fragments = fragments.saturating_add(ranges.len());
            limit(fragments, maximum)?;
            let intervals = ValidInterval::intersect_unions(&[field.fact.valid], &ranges);
            if intervals.is_empty() {
                continue;
            }
            mask.insert(i as u32);
            if intervals != [field.fact.valid] {
                partial.insert(field_key(field), intervals);
            }
        }
        Ok(mask)
    }
    fn emit(&self, out: &mut Vec<SearchHit>, field: &FieldChange, score: f64) {
        let mut emit = |valid| {
            let mut row = hit(field, score);
            row.fact.valid = valid;
            out.push(row);
        };
        match self {
            Self::Point(t) => emit(ValidInterval::at(*t)),
            Self::History(partial) => {
                if let Some(ranges) = partial.get(&field_key(field)) {
                    for &valid in ranges {
                        emit(valid);
                    }
                } else {
                    emit(field.fact.valid);
                }
            }
        }
    }
}
fn active(f: &FieldChange, ctx: &AuthContext) -> bool {
    ctx.snapshot.valid_at.is_none_or(|at| {
        at >= f.fact.valid.start() && f.fact.valid.end().is_none_or(|end| at < end)
    })
}
fn physical(e: crate::SegmentError) -> Error {
    backend("search immutable segment", e)
}
fn query_error(e: crate::SegmentError) -> Error {
    Error::InvalidInput {
        field: "vector query",
        reason: e.to_string(),
    }
}
fn text_error(e: text::TextError) -> Error {
    backend("search full text", e)
}
fn limit(n: usize, max: usize) -> Result<()> {
    if n > max || n > u32::MAX as usize {
        return Err(invalid(
            "search budget",
            "field or node work exceeds the bound",
        ));
    }
    Ok(())
}
fn hit(f: &FieldChange, score: f64) -> SearchHit {
    SearchHit {
        fact: f.fact.clone(),
        model_id: f.model_id,
        score,
    }
}
fn ranked(mut hits: Vec<SearchHit>, k: usize, ascending: bool) -> Vec<SearchHit> {
    hits.sort_unstable_by(|a, b| {
        let score = if ascending {
            a.score.total_cmp(&b.score)
        } else {
            b.score.total_cmp(&a.score)
        };
        score.then_with(|| {
            (a.fact.subject, a.fact.valid.start(), a.fact.handle.id).cmp(&(
                b.fact.subject,
                b.fact.valid.start(),
                b.fact.handle.id,
            ))
        })
    });
    hits.truncate(k);
    hits
}
impl SnapshotSearch {
    pub async fn open(
        storage: &dyn StorageBackend,
        catalog: &dyn CatalogControlPlane,
        security: &dyn SecurityEvaluator,
        ctx: &AuthContext,
        budget: GraphBudget,
    ) -> Result<Self> {
        Self::open_with_analyzers(
            storage,
            catalog,
            security,
            ctx,
            budget,
            Arc::new(text::TextAnalyzerRegistry::default()),
        )
        .await
    }

    /// Pin a registry for both sealed indexes and the snapshot's L0 fields.
    /// Every sealed text profile and epoch must be registered when opening.
    pub async fn open_with_analyzers(
        storage: &dyn StorageBackend,
        catalog: &dyn CatalogControlPlane,
        security: &dyn SecurityEvaluator,
        ctx: &AuthContext,
        budget: GraphBudget,
        registry: Arc<text::TextAnalyzerRegistry>,
    ) -> Result<Self> {
        let view = &ctx.snapshot;
        let mut hit_intervals = match view.valid_at {
            Some(t) => HitIntervals::Point(t),
            None => {
                security.historical_grants(ctx, &[]).await?.into_rows(0)?;
                HitIntervals::History(BTreeMap::new())
            }
        };
        let manifest = catalog
            .read_manifest(&view.branch, Some(view.commit))
            .await?;
        if manifest.branch != view.branch
            || manifest.commit > view.commit
            || manifest.segment_checkpoint > manifest.commit
        {
            return Err(invalid("manifest", "inconsistent search snapshot"));
        }
        limit(manifest.segments.len(), budget.max_segments)?;
        let media = storage
            .media_delta_v2(view, manifest.segment_checkpoint)
            .await?;
        limit(media.nodes.len(), budget.max_nodes)?;
        limit(media.fields.len(), budget.max_edges)?;
        let nodes = media.nodes.into_iter().collect::<BTreeMap<_, _>>();
        let mut hot = BTreeMap::new();
        for f in media.fields {
            if f.fact.handle.tenant != view.branch.tenant {
                return Err(Error::PermissionDenied);
            }
            hot.insert(field_key(&f), f);
        }
        let mut parts = Vec::new();
        let mut hot_denied = BTreeSet::new();
        let hot_subjects = hot
            .values()
            .map(|f| f.fact.subject)
            .collect::<BTreeSet<_>>();
        let mut work = hot.len();
        let mut segments = Vec::with_capacity(manifest.segments.len());
        for &id in manifest.segments.iter() {
            let seg = storage.open_segment(id).await?;
            if seg.id != id {
                return Err(corrupt("unexpected content address"));
            }
            segments.push(seg);
        }
        crate::set::check_search_owners(&segments).map_err(physical)?;
        for seg in &segments {
            let r = SegmentReader::open(seg).map_err(physical)?;
            if r.header().tenant != view.branch.tenant {
                return Err(Error::PermissionDenied);
            }
            let ordinals = security.allowed_ordinals(ctx, seg.id).await?;
            let visible = |ord: LocalOrdinal, subject: NodeId| -> Result<bool> {
                let alive = match nodes.get(&subject) {
                    Some(alive) => *alive,
                    None => r.is_alive(ord).map_err(physical)?,
                };
                Ok(alive && ordinals.contains(ord.0))
            };
            for &subject in &hot_subjects {
                if let Some(ord) = r.ordinal(subject).map_err(physical)?
                    && !visible(ord, subject)?
                {
                    hot_denied.insert(subject);
                }
            }
            let fields = StoredFields::open(&r)?;
            let vectors = vector::VectorIndex::open(&r).map_err(physical)?;
            let text = if r.header().capabilities & crate::format::TEXT != 0 {
                Some(text::TextIndex::open_with_registry(seg, &registry).map_err(text_error)?)
            } else {
                None
            };
            fields.check(&r, vectors.as_ref(), text.as_ref())?;
            let slots = v3::SlotIndex::open(&r).map_err(physical)?;
            let fields = SearchFields::open(
                fields,
                slots.as_ref(),
                &r,
                budget.max_edges.saturating_sub(work),
            )?;
            let count = fields.texts.len() + fields.vectors.values().map(Vec::len).sum::<usize>();
            work = work.saturating_add(count);
            limit(work, budget.max_edges)?;
            let mut candidates = Vec::new();
            let mut ids = Vec::new();
            for (text, group) in fields
                .vectors
                .values()
                .map(|g| (false, g))
                .chain(std::iter::once((true, &fields.texts)))
            {
                for (i, f) in group.iter().enumerate() {
                    if hot.contains_key(&field_key(f)) || !active(f, ctx) {
                        continue;
                    }
                    let ord = r
                        .ordinal(f.fact.subject)
                        .map_err(physical)?
                        .ok_or_else(|| corrupt("unowned field"))?;
                    if visible(ord, f.fact.subject)? {
                        candidates.push(f);
                        ids.push((
                            text,
                            (f.fact.predicate, f.model_id, f.format.modality()),
                            i as u32,
                        ));
                    }
                }
            }
            let allowed = hit_intervals
                .mask(security, ctx, &candidates, budget.max_edges)
                .await?;
            let mut part = Part {
                fields,
                slots,
                vectors,
                text,
                vector_mask: BTreeMap::new(),
                text_mask: RoaringBitmap::new(),
            };
            for row in allowed.iter() {
                let &(text, key, id) = ids
                    .get(row as usize)
                    .ok_or_else(|| corrupt("security bitmap exceeds input rows"))?;
                if text {
                    part.text_mask.insert(id);
                } else {
                    part.vector_mask.entry(key).or_default().insert(id);
                }
            }
            parts.push(part);
        }
        let candidates = hot
            .into_values()
            .filter(|f| {
                f.value.is_some()
                    && active(f, ctx)
                    && nodes.get(&f.fact.subject) != Some(&false)
                    && !hot_denied.contains(&f.fact.subject)
            })
            .collect::<Vec<_>>();
        let allowed = hit_intervals
            .mask(
                security,
                ctx,
                &candidates.iter().collect::<Vec<_>>(),
                budget.max_edges,
            )
            .await?;
        let hot = candidates
            .into_iter()
            .enumerate()
            .filter_map(|(i, f)| allowed.contains(i as u32).then_some(f))
            .collect();
        Ok(Self {
            visible: hit_intervals,
            snapshot: view.clone(),
            analyzers: registry,
            parts,
            hot,
        })
    }
    /// Each hit identifies one field interval, including when valid_at selects all history.
    /// Each sealed segment and the eligible L0 vectors have an independent search budget.
    pub fn vectors(
        &self,
        predicate: PredId,
        model: u32,
        query: &[f32],
        k: usize,
        budget: vector::SearchBudget,
    ) -> Result<Vec<SearchHit>> {
        if query.is_empty() || !query.iter().all(|v| v.is_finite()) {
            return Err(invalid("query vector", "expected finite components"));
        }
        if k > budget.max_scores || k > budget.max_rerank {
            return Err(invalid(
                "vector search budget",
                "k exceeds score or rerank budget",
            ));
        }
        if k == 0 {
            return Ok(Vec::new());
        }
        let mut hits = Vec::new();
        for p in &self.parts {
            let Some(mask) = p.vector_mask.get(&(predicate, model, Modality::Dense)) else {
                continue;
            };
            if mask.is_empty() {
                continue;
            }
            if let Some(slot) = p
                .slots
                .as_ref()
                .and_then(|s| s.field(predicate, model, Modality::Dense))
            {
                if !matches!(
                    slot.spec.format,
                    FieldFormat::Dense {
                        metric: VectorMetric::SquaredL2,
                        ..
                    }
                ) {
                    return Err(invalid(
                        "vector query",
                        "metric-specific slot query required",
                    ));
                }
                let q = FieldValue::Dense(query.into());
                for (row, distance) in slot.search(&q, mask, k, budget).map_err(physical)?.hits {
                    self.visible.emit(
                        &mut hits,
                        &p.fields.vectors[&(predicate, model, Modality::Dense)][row as usize],
                        distance,
                    );
                }
                continue;
            }
            let field = p
                .vectors
                .as_ref()
                .and_then(|v| v.field(predicate, model))
                .ok_or_else(|| corrupt("missing vector field"))?;
            for (row, distance) in field.search(query, mask, k, budget).map_err(physical)?.hits {
                self.visible.emit(
                    &mut hits,
                    &p.fields.vectors[&(predicate, model, Modality::Dense)][row as usize],
                    distance,
                );
            }
        }
        let mut scored = 0;
        for f in &self.hot {
            if f.fact.predicate == predicate
                && f.model_id == model
                && let Some(FieldValue::Dense(v)) = &f.value
            {
                if scored == budget.max_scores {
                    return Err(invalid(
                        "vector search budget",
                        "direct L0 scan exceeds score budget",
                    ));
                }
                scored += 1;
                if v.len() != query.len() {
                    return Err(invalid("query vector", "dimension mismatch"));
                }
                if !matches!(
                    f.format,
                    FieldFormat::Dense {
                        metric: VectorMetric::SquaredL2,
                        ..
                    }
                ) {
                    return Err(invalid(
                        "vector query",
                        "metric-specific slot query required",
                    ));
                }
                let d = vector::squared_l2(query, v).map_err(physical)?;
                self.visible.emit(&mut hits, f, d);
            }
        }
        Ok(ranked(hits, k, true))
    }
    pub fn text(
        &self,
        predicate: PredId,
        model: u32,
        query: &str,
        k: usize,
    ) -> Result<Vec<SearchHit>> {
        self.text_with_analyzer(
            predicate,
            model,
            query,
            k,
            &text::AnalyzerSpec::default_spec(),
        )
    }

    /// Search with the analyzer of the visible sealed rows in this slot.
    /// An L0-only slot has no sealed specification and uses the default.
    /// A mixed slot is rejected by the same check as an explicit query.
    pub fn text_for_slot(
        &self,
        predicate: PredId,
        model: u32,
        query: &str,
        k: usize,
    ) -> Result<Vec<SearchHit>> {
        for part in &self.parts {
            if let Some(index) = &part.text
                && part.text_mask.iter().any(|row| {
                    let field = &part.fields.texts[row as usize];
                    field.fact.predicate == predicate && field.model_id == model
                })
            {
                return self.text_with_analyzer(predicate, model, query, k, index.analyzer_spec());
            }
        }
        self.text(predicate, model, query, k)
    }

    /// Rank one visible text slot against global BM25 statistics. A sealed
    /// contribution from a different profile or epoch invalidates the query,
    /// even if none of its documents would match the terms.
    pub fn text_with_analyzer(
        &self,
        predicate: PredId,
        model: u32,
        query: &str,
        k: usize,
        spec: &text::AnalyzerSpec,
    ) -> Result<Vec<SearchHit>> {
        let mut analyzer = self.analyzers.get(spec).map_err(text_error)?;
        let in_slot = |f: &FieldChange| f.fact.predicate == predicate && f.model_id == model;
        for p in &self.parts {
            if let Some(idx) = &p.text
                && idx.analyzer_spec() != spec
                && p.text_mask
                    .iter()
                    .any(|row| in_slot(&p.fields.texts[row as usize]))
            {
                return Err(invalid(
                    "text analyzer",
                    "profile or epoch differs from a visible sealed text index",
                ));
            }
        }
        let mut terms = text::tokenize_with(&mut analyzer, query);
        terms.sort_unstable();
        terms.dedup();
        if terms.is_empty() || k == 0 {
            return Ok(Vec::new());
        }
        let mut stats = text::CorpusStats::new(terms.len());
        let mut matches = Vec::new();
        for p in &self.parts {
            let Some(idx) = &p.text else { continue };
            if idx.analyzer_spec() != spec {
                continue;
            }
            let candidates = idx
                .candidates(&terms, |row, _| {
                    p.text_mask.contains(row) && in_slot(&p.fields.texts[row as usize])
                })
                .map_err(text_error)?;
            stats.merge(&candidates.stats).map_err(text_error)?;
            for m in candidates.matches {
                matches.push((&p.fields.texts[m.source_row as usize], m));
            }
        }
        let mut candidates = text::TextCandidates::new(terms.len());
        for (i, f) in self.hot.iter().enumerate() {
            if in_slot(f)
                && let Some(FieldValue::Text(doc)) = &f.value
            {
                candidates
                    .push_hot_with_analyzer(i as u32, doc, &terms, &mut analyzer)
                    .map_err(text_error)?;
            }
        }
        stats.merge(&candidates.stats).map_err(text_error)?;
        for m in candidates.matches {
            matches.push((&self.hot[m.source_row as usize], m));
        }
        let mut hits = Vec::with_capacity(matches.len());
        for (field, m) in matches {
            self.visible.emit(
                &mut hits,
                field,
                f64::from(m.score(&stats).map_err(text_error)?),
            );
        }
        Ok(ranked(hits, k, false))
    }

    /// Resolve an exact Stated body version using the same masks, liveness,
    /// L0 replacement and historical authorization as full text retrieval.
    pub fn source_witness(&self, passage: NodeId, body: FactId) -> Vec<FactRecord> {
        let key = ExtractionSource { passage, body };
        self.source_witnesses(&[key].into_iter().collect())
            .remove(&key)
            .unwrap_or_default()
    }

    /// Resolve independent source versions in one pass over visible witnesses.
    pub fn source_witnesses(
        &self,
        requested: &BTreeSet<ExtractionSource>,
    ) -> BTreeMap<ExtractionSource, Vec<FactRecord>> {
        let mut result = BTreeMap::<ExtractionSource, Vec<FactRecord>>::new();
        for f in self
            .parts
            .iter()
            .flat_map(|p| p.text_mask.iter().map(|i| &p.fields.texts[i as usize]))
            .chain(
                self.hot
                    .iter()
                    .filter(|f| matches!(f.value, Some(FieldValue::Text(_)))),
            )
        {
            let key = ExtractionSource {
                passage: f.fact.subject,
                body: f.fact.handle.id,
            };
            if f.fact.handle.kind != FactKind::Stated || !requested.contains(&key) {
                continue;
            }
            let found = result.entry(key).or_default();
            if matches!(self.visible, HitIntervals::Point(_)) {
                found.push(f.fact.clone());
            } else {
                let mut rows = Vec::new();
                self.visible.emit(&mut rows, f, 0.0);
                found.extend(rows.into_iter().map(|r| r.fact));
            }
        }
        result
    }

    /// Expose only eligible media witnesses whose exact versions contributed to a stored decision.
    pub fn decision_witnesses(&self, ids: &BTreeSet<FactId>) -> Vec<FactRecord> {
        let mut out = Vec::new();
        let mut emit = |f: &FieldChange| {
            if ids.contains(&f.fact.handle.id) {
                self.visible.emit(&mut out, f, 0.0);
            }
        };
        for p in &self.parts {
            for i in &p.text_mask {
                emit(&p.fields.texts[i as usize]);
            }
            for (key, mask) in &p.vector_mask {
                for i in mask {
                    emit(&p.fields.vectors[key][i as usize]);
                }
            }
        }
        for f in &self.hot {
            emit(f);
        }
        out.into_iter().map(|hit| hit.fact).collect()
    }

    /// Apply a stricter proof scope before computing field ranks or corpus statistics.
    /// The callback only sees fields that passed the snapshot's temporal and row grants.
    pub fn restrict_fields(&mut self, mut keep: impl FnMut(&FactRecord) -> bool) {
        self.restrict_media(|_, _, _, fact| keep(fact));
    }

    /// Restrict eligible fields by their exact catalog slot and evidence.
    pub fn restrict_media(
        &mut self,
        mut keep: impl FnMut(PredId, u32, Modality, &FactRecord) -> bool,
    ) {
        self.hot
            .retain(|f| keep(f.fact.predicate, f.model_id, f.format.modality(), &f.fact));
        for p in &mut self.parts {
            let removed: Vec<_> = p
                .text_mask
                .iter()
                .filter(|&i| {
                    let f = &p.fields.texts[i as usize];
                    !keep(f.fact.predicate, f.model_id, Modality::Text, &f.fact)
                })
                .collect();
            for i in removed {
                p.text_mask.remove(i);
            }
            for (key, mask) in &mut p.vector_mask {
                let removed: Vec<_> = mask
                    .iter()
                    .filter(|&i| {
                        !keep(key.0, key.1, key.2, &p.fields.vectors[key][i as usize].fact)
                    })
                    .collect();
                for i in removed {
                    mask.remove(i);
                }
            }
        }
    }
    /// BM25 document frequencies depend on authorized nonmatching documents too.
    pub fn text_corpus_trust(&self, predicate: PredId, model: u32) -> TrustTier {
        self.parts
            .iter()
            .flat_map(|p| p.text_mask.iter().map(|i| &p.fields.texts[i as usize]))
            .chain(
                self.hot
                    .iter()
                    .filter(|row| matches!(row.value, Some(FieldValue::Text(_)))),
            )
            .filter(|row| row.fact.predicate == predicate && row.model_id == model)
            .fold(TrustTier::SystemVerified, |trust, row| {
                trust.combine(row.fact.handle.trust)
            })
    }
}
