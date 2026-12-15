use super::*;
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Opt-in dense/MRL search. No links are walked and the caller's score
/// and raw-read limits are hard caps. The existing ANN API is unchanged.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum DenseSearchOptions {
    /// Score every eligible quantized row, then rank the shortlist by
    /// original vectors. This removes navigation loss, not quantization loss.
    HighRecall(SearchBudget),
    /// Score every eligible original vector, including all MRL coordinates.
    Exact(SearchBudget),
}

impl DenseSearchOptions {
    pub(crate) fn shortlist(self, n: usize, k: usize) -> SegmentResult<usize> {
        if k == 0 {
            return Ok(0);
        }
        let budget = match self {
            Self::HighRecall(b) | Self::Exact(b) => b,
        };
        if n > budget.max_scores || k.min(n) > budget.max_rerank {
            return Err(Invalid("insufficient dense search budget"));
        }
        match self {
            Self::Exact(_) if n > budget.max_rerank => Err(Invalid("exact raw-read budget")),
            Self::Exact(_) => Ok(n),
            Self::HighRecall(_) => Ok(n.min(budget.max_rerank)),
        }
    }
}

pub struct PreparedCoarse<'a> {
    spec: &'a SlotSpec,
    original: &'a FieldValue,
    rotated: Vec<f64>,
    lut: Option<quant::Query>,
}
impl<'a> PreparedCoarse<'a> {
    pub fn new(spec: &'a SlotSpec, query: &'a FieldValue) -> SegmentResult<Self> {
        spec.validate_query(query)?;
        let mut rotated = Vec::new();
        let lut = if spec.bits == 0 {
            None
        } else {
            let coarse = spec.coarse(query, true)?;
            quant::Rotation::new(coarse.len(), spec.rotation_seed).apply(&coarse, &mut rotated);
            Some(quant::Query::new(&rotated))
        };
        Ok(Self {
            spec,
            original: query,
            rotated,
            lut,
        })
    }
    fn score(&self, bytes: &[u8], norm: f64, factor: f64) -> SegmentResult<f64> {
        let q = self.lut.as_ref().ok_or(Invalid("missing coarse query"))?;
        if !norm.is_finite() || !factor.is_finite() || norm < 0. || factor < 0. {
            return Err(Invalid("invalid quantization factors"));
        }
        Ok(if self.spec.coarse_ip() {
            q.dot(bytes, self.spec.bits, factor, true)
        } else {
            q.estimate(bytes, self.spec.bits, norm, factor, true)
        })
    }
    pub fn estimate(&self, slot: &Slot, row: u32) -> SegmentResult<f64> {
        if self.spec.digest() != slot.spec.digest() {
            return Err(Invalid("coarse slot definition mismatch"));
        }
        if let Some(f) = &slot.dense {
            let rec = f.record(row)?;
            self.score(
                f.code(row),
                f64::from_be_bytes(fixed(rec, 16)?),
                f64::from_be_bytes(fixed(rec, 24)?),
            )
        } else {
            slot.exact(row, self.original)
        }
    }
    pub fn estimate_hot(&self, value: &FieldValue) -> SegmentResult<f64> {
        if self.spec.bits == 0 {
            return exact_score(self.spec, self.original, value);
        }
        let input = self.spec.coarse(value, false)?;
        let mut rotated = Vec::new();
        quant::Rotation::new(input.len(), self.spec.rotation_seed).apply(&input, &mut rotated);
        let mut code = Vec::new();
        let (norm, factor) = quant::encode(&rotated, self.spec.bits, &mut code, &mut Vec::new());
        self.score(&code, norm, factor)
    }
}
#[derive(Clone, Copy, Debug)]
struct Rank {
    cost: f64,
    row: u32,
}
impl PartialEq for Rank {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}
impl Eq for Rank {}
impl PartialOrd for Rank {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Rank {
    fn cmp(&self, o: &Self) -> Ordering {
        self.cost.total_cmp(&o.cost).then(self.row.cmp(&o.row))
    }
}
fn cost(metric: VectorMetric, value: f64) -> f64 {
    if value == 0. {
        0.
    } else if matches!(metric, VectorMetric::SquaredL2 | VectorMetric::Hamming) {
        value
    } else {
        -value
    }
}
impl Slot {
    /// Explicit scan modes for one revision-3 field. The bitmap must already
    /// account for authorization, temporal visibility and newer L0 versions.
    /// For a whole snapshot use SnapshotSearch::dense_with_options instead.
    pub fn search_with_options(
        &self,
        query: &FieldValue,
        mask: &RoaringBitmap,
        k: usize,
        options: DenseSearchOptions,
    ) -> SegmentResult<SearchResult> {
        if self.spec.format.modality() != Modality::Dense {
            return Err(Invalid("dense or Matryoshka field required"));
        }
        let prepared = self.prepare(query)?;
        let n = self.eligible_count(mask)?;
        let limit = options.shortlist(n, k)?;
        let rows = if limit == 0 {
            Vec::new()
        } else if limit == n {
            mask.iter().map(|r| (r, 0.)).collect()
        } else {
            let coarse = PreparedCoarse::new(&self.spec, query)?;
            self.dense_candidates(&coarse, mask, limit)?
        };
        let mut hits = rows;
        for (row, score) in &mut hits {
            *score = self.exact_prepared(*row, &prepared)?;
        }
        hits.sort_unstable_by(|a, b| {
            cost(self.spec.metric, a.1)
                .total_cmp(&cost(self.spec.metric, b.1))
                .then(a.0.cmp(&b.0))
        });
        hits.truncate(k);
        Ok(SearchResult {
            route: SearchRoute::Direct,
            scored: if k == 0 { 0 } else { n },
            routing_scores: 0,
            links: 0,
            reranked: limit,
            hits,
        })
    }

    // Scores are normalized to ascending cost for cross-segment nomination.
    pub(crate) fn dense_candidates(
        &self,
        query: &PreparedCoarse<'_>,
        mask: &RoaringBitmap,
        limit: usize,
    ) -> SegmentResult<Vec<(u32, f64)>> {
        if self.spec.digest() != query.spec.digest() {
            return Err(Invalid("dense slot definition mismatch"));
        }
        self.eligible_count(mask)?;
        self.dense
            .as_ref()
            .ok_or(Invalid("missing dense codes"))?
            .quantized_candidates(
                query.lut.as_ref().ok_or(Invalid("missing search LUT"))?,
                mask,
                limit,
            )
    }

    fn eligible_count(&self, mask: &RoaringBitmap) -> SegmentResult<usize> {
        if mask.max().is_some_and(|i| i as usize >= self.rows()) {
            return Err(Invalid("invalid slot row mask"));
        }
        Ok(mask.len() as usize)
    }
    pub fn candidates(
        &self,
        query: &FieldValue,
        mask: &RoaringBitmap,
        count: usize,
        budget: SearchBudget,
    ) -> SegmentResult<SearchResult> {
        let n = self.eligible_count(mask)?;
        let mut result = SearchResult {
            route: SearchRoute::for_mask(mask.len() as u32, self.rows() as u32),
            hits: Vec::new(),
            scored: 0,
            routing_scores: 0,
            reranked: 0,
            links: 0,
        };
        self.spec.validate_query(query)?;
        if count == 0 || n == 0 {
            return Ok(result);
        }
        let count = count.min(n);
        if count > budget.max_scores || count > budget.max_rerank {
            return Err(Invalid("candidate budget"));
        }
        let prepared = PreparedCoarse::new(&self.spec, query)?;
        if self.spec.bits != 0
            && self.spec.coarse_ip()
            && prepared.rotated.iter().all(|&v| v == 0.0)
        {
            // All FDE inner products are zero. The canonical row order breaks
            // ties even for disconnected graphs, without reading any code.
            result.route = SearchRoute::Direct;
            result.hits = mask.iter().take(count).map(|row| (row, 0.0)).collect();
            return Ok(result);
        }
        if self.spec.fde.as_ref().is_some_and(|f| f.revision >= 2) && n <= budget.max_scores {
            // Complete, authorized code scan fits the request. It avoids graph
            // nomination loss without touching raw tokens outside the shortlist.
            result.route = SearchRoute::Direct;
        }
        let rows = if let Some(f) = &self.dense {
            if result.route == SearchRoute::Direct {
                if n > budget.max_scores {
                    return Err(Invalid("coarse scan exceeds score budget"));
                }
                result.scored = n;
                f.quantized_candidates(
                    prepared.lut.as_ref().ok_or(Invalid("missing search LUT"))?,
                    mask,
                    count,
                )?
            } else {
                if budget.max_links == 0 {
                    return Err(Invalid("zero navigation budget"));
                }
                let mut graph_budget = budget;
                graph_budget.max_rerank = count;
                let ef = count.saturating_mul(6).max(32).min(budget.max_scores);
                f.walk_candidates(
                    &prepared.rotated,
                    mask,
                    count,
                    ef,
                    graph_budget,
                    &mut result,
                )?
            }
        } else {
            if n > budget.max_scores {
                return Err(Invalid("binary scan exceeds score budget"));
            }
            result.route = SearchRoute::Direct;
            result.scored = n;
            let mut best = BinaryHeap::new();
            for row in mask {
                let hit = Rank {
                    row,
                    cost: cost(self.spec.metric, prepared.estimate(self, row)?),
                };
                if best.len() < count {
                    best.push(hit);
                } else if let Some(mut worst) = best.peek_mut()
                    && hit < *worst
                {
                    *worst = hit;
                }
            }
            result.hits = best
                .into_sorted_vec()
                .into_iter()
                .map(|h| (h.row, cost(self.spec.metric, h.cost)))
                .collect();
            return Ok(result);
        };
        // The walker already ranked these rows using the same calibrated costs.
        result.hits = rows
            .into_iter()
            .map(|(row, rank)| (row, cost(self.spec.metric, rank)))
            .collect();
        Ok(result)
    }
    pub fn search(
        &self,
        query: &FieldValue,
        mask: &RoaringBitmap,
        k: usize,
        budget: SearchBudget,
    ) -> SegmentResult<SearchResult> {
        Ok(self.search_with_candidates(query, mask, k, budget)?.0)
    }
    /// Return the actual shortlist along with the final results for recall and I/O accounting.
    /// Direct raw scans return their complete visible input in row order.
    pub fn search_with_candidates(
        &self,
        query: &FieldValue,
        mask: &RoaringBitmap,
        k: usize,
        budget: SearchBudget,
    ) -> SegmentResult<(SearchResult, Vec<(u32, f64)>)> {
        let prepared = self.prepare(query)?;
        let n = self.eligible_count(mask)?;
        let cap = self
            .spec
            .rerank_limit(n)
            .min(budget.max_rerank)
            .min(budget.max_scores);
        if k.min(n) > budget.max_rerank
            || k.min(n) > budget.max_scores
            || (self.spec.fde.as_ref().is_some_and(|f| f.revision >= 2) && k.min(n) > cap)
        {
            return Err(Invalid("insufficient search budget"));
        }
        let direct = n <= cap;
        let mut result = if direct || k == 0 {
            SearchResult {
                route: SearchRoute::Direct,
                hits: if k == 0 {
                    vec![]
                } else {
                    mask.iter().map(|r| (r, 0.)).collect()
                },
                scored: if k == 0 { 0 } else { n },
                routing_scores: 0,
                links: 0,
                reranked: 0,
            }
        } else {
            self.candidates(query, mask, cap.max(k.min(n)), budget)?
        };
        let shortlist = result.hits.clone();
        if self.spec.bits == 0 && !direct {
            result.hits.truncate(k);
            return Ok((result, shortlist));
        }
        result.reranked = result.hits.len();
        for (row, score) in &mut result.hits {
            *score = self.exact_prepared(*row, &prepared)?;
        }
        result.hits.sort_unstable_by(|a, b| {
            cost(self.spec.metric, a.1)
                .total_cmp(&cost(self.spec.metric, b.1))
                .then(a.0.cmp(&b.0))
        });
        result.hits.truncate(k);
        Ok((result, shortlist))
    }
}
