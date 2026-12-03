//! Snapshot-pinned search over sealed fields and the branch's committed L0.
use crate::{
    SegmentReader, backend, corrupt, graph::GraphBudget, invalid, search_fields::StoredFields,
    text, vector,
};
use ontobase_traits::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub fact: FactRecord,
    pub model_id: u32,
    /// Exact squared L2 distance for vectors, global BM25 score for text.
    pub score: f64,
}
struct Part {
    fields: StoredFields,
    vectors: Option<vector::VectorIndex>,
    text: Option<text::TextIndex>,
    vector_mask: BTreeMap<(PredId, u32), RoaringBitmap>,
    text_mask: RoaringBitmap,
}
pub struct SnapshotSearch {
    pub snapshot: SnapshotView,
    parts: Vec<Part>,
    hot: Vec<FieldChange>,
    visible: HitIntervals,
}

type FieldKey = (NodeId, PredId, u32, bool, TimestampNs);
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
                partial.insert(field.key(), intervals);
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
                if let Some(ranges) = partial.get(&field.key()) {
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
            .media_delta(view, manifest.segment_checkpoint)
            .await?;
        limit(media.nodes.len(), budget.max_nodes)?;
        limit(media.fields.len(), budget.max_edges)?;
        let nodes = media.nodes.into_iter().collect::<BTreeMap<_, _>>();
        let mut hot = BTreeMap::new();
        for f in media.fields {
            if f.fact.handle.tenant != view.branch.tenant {
                return Err(Error::PermissionDenied);
            }
            hot.insert(f.key(), f);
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
            let text = if r.header().capabilities & 8 != 0 {
                Some(text::TextIndex::open(seg).map_err(text_error)?)
            } else {
                None
            };
            fields.check(&r, vectors.as_ref(), text.as_ref())?;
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
                    if hot.contains_key(&f.key()) || !active(f, ctx) {
                        continue;
                    }
                    let ord = r
                        .ordinal(f.fact.subject)
                        .map_err(physical)?
                        .ok_or_else(|| corrupt("unowned field"))?;
                    if visible(ord, f.fact.subject)? {
                        candidates.push(f);
                        ids.push((text, f.fact.predicate, f.model_id, i as u32));
                    }
                }
            }
            let allowed = hit_intervals
                .mask(security, ctx, &candidates, budget.max_edges)
                .await?;
            let mut part = Part {
                fields,
                vectors,
                text,
                vector_mask: BTreeMap::new(),
                text_mask: RoaringBitmap::new(),
            };
            for row in allowed.iter() {
                let &(text, pred, model, id) = ids
                    .get(row as usize)
                    .ok_or_else(|| corrupt("security bitmap exceeds input rows"))?;
                if text {
                    part.text_mask.insert(id);
                } else {
                    part.vector_mask
                        .entry((pred, model))
                        .or_default()
                        .insert(id);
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
            let Some(mask) = p.vector_mask.get(&(predicate, model)) else {
                continue;
            };
            let field = p
                .vectors
                .as_ref()
                .and_then(|v| v.field(predicate, model))
                .ok_or_else(|| corrupt("missing vector field"))?;
            for (row, distance) in field.search(query, mask, k, budget).map_err(physical)?.hits {
                self.visible.emit(
                    &mut hits,
                    &p.fields.vectors[&(predicate, model)][row as usize],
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
        let mut terms = text::tokenize(query);
        terms.sort_unstable();
        terms.dedup();
        if terms.is_empty() || k == 0 {
            return Ok(Vec::new());
        }
        let mut stats = text::CorpusStats::new(terms.len());
        let mut matches = Vec::new();
        for p in &self.parts {
            let Some(idx) = &p.text else { continue };
            let candidates = idx
                .candidates(&terms, |row, _| {
                    let f = &p.fields.texts[row as usize];
                    p.text_mask.contains(row)
                        && f.fact.predicate == predicate
                        && f.model_id == model
                })
                .map_err(text_error)?;
            stats.merge(&candidates.stats).map_err(text_error)?;
            for m in candidates.matches {
                matches.push((&p.fields.texts[m.source_row as usize], m));
            }
        }
        let mut candidates = text::TextCandidates::new(terms.len());
        for (i, f) in self.hot.iter().enumerate() {
            if f.fact.predicate == predicate
                && f.model_id == model
                && let Some(FieldValue::Text(doc)) = &f.value
            {
                candidates
                    .push_hot(i as u32, doc, &terms)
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
        self.hot.retain(|f| keep(&f.fact));
        for p in &mut self.parts {
            let removed: Vec<_> = p
                .text_mask
                .iter()
                .filter(|&i| !keep(&p.fields.texts[i as usize].fact))
                .collect();
            for i in removed {
                p.text_mask.remove(i);
            }
            for (key, mask) in &mut p.vector_mask {
                let removed: Vec<_> = mask
                    .iter()
                    .filter(|&i| !keep(&p.fields.vectors[key][i as usize].fact))
                    .collect();
                for i in removed {
                    mask.remove(i);
                }
            }
        }
    }
    /// Deterministic grounding over authorized originals. A graph built with a
    /// hidden row can choose a different ANN frontier even with a result mask.
    pub fn grounded_vectors(
        &self,
        predicate: PredId,
        model: u32,
        query: &[f32],
        max_components: usize,
    ) -> Result<Vec<SearchHit>> {
        if query.is_empty() || !query.iter().all(|v| v.is_finite()) {
            return Err(invalid("query vector", "expected finite coordinates"));
        }
        let mut hits = Vec::new();
        let mut work = 0usize;
        let mut score = |witness: &FieldChange, vector: &[f32]| -> Result<()> {
            work = work.saturating_add(query.len());
            limit(work, max_components)?;
            let distance = vector::squared_l2(query, vector).map_err(physical)?;
            self.visible.emit(&mut hits, witness, distance);
            Ok(())
        };
        for part in &self.parts {
            if let Some(mask) = part.vector_mask.get(&(predicate, model)) {
                let field = part
                    .vectors
                    .as_ref()
                    .and_then(|idx| idx.field(predicate, model))
                    .ok_or_else(|| corrupt("missing vector field"))?;
                for row in mask {
                    score(
                        &part.fields.vectors[&(predicate, model)][row as usize],
                        &field.values(row).map_err(physical)?,
                    )?;
                }
            }
        }
        for row in &self.hot {
            if row.fact.predicate == predicate
                && row.model_id == model
                && let Some(FieldValue::Dense(values)) = &row.value
            {
                score(row, values)?;
            }
        }
        Ok(ranked(hits, usize::MAX, true))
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
