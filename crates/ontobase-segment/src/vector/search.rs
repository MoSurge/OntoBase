use super::{DenseField, kernels, quant};
use crate::{SegmentError::Invalid, SegmentResult, format::fixed};
use ontobase_traits::RoaringBitmap;
use std::{
    cmp::{Ordering, Reverse},
    collections::BinaryHeap,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchRoute {
    Direct,
    Acorn1,
    MaskedWalk,
}

impl SearchRoute {
    pub fn for_mask(eligible: u32, rows: u32) -> Self {
        if eligible < 2000 || u64::from(eligible) * 1000 < u64::from(rows) * 8 {
            Self::Direct
        } else if u64::from(eligible) * 4 <= u64::from(rows) {
            Self::Acorn1
        } else {
            Self::MaskedWalk
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SearchBudget {
    /// Maximum distance evaluations, including routing prototypes and visible
    /// quantized rows (or exact rows on the direct route).
    pub max_scores: usize,
    /// Includes all inspected one- and two-hop graph links.
    pub max_links: usize,
    /// Maximum quantized candidates to re-read at full precision.
    pub max_rerank: usize,
}
impl Default for SearchBudget {
    fn default() -> Self {
        // Per-field safety limits. Normal graph termination depends on the
        // quality of the current beam, independently of these ceilings.
        Self {
            max_scores: 8192,
            max_links: 65_536,
            max_rerank: 256,
        }
    }
}
impl SearchBudget {
    /// Tighter interactive latency profile. On weakly clustered embeddings the
    /// navigation budget can expire before reaching the true nearest points.
    pub fn low_latency() -> Self {
        Self {
            max_scores: 2048,
            max_links: 24_576,
            max_rerank: 96,
        }
    }
    pub(super) fn default_ef(&self, k: usize) -> usize {
        k.saturating_mul(6)
            .max(32)
            .min(self.max_rerank)
            .min(self.max_scores)
    }
}

#[derive(Debug)]
pub struct SearchResult {
    pub route: SearchRoute,
    pub hits: Vec<(u32, f64)>,
    pub scored: usize,
    /// Subset of `scored` spent on aggregate routing prototypes.
    pub routing_scores: usize,
    pub links: usize,
    pub reranked: usize,
}

#[derive(Debug, Clone, Copy)]
struct Candidate {
    cost: f64,
    row: u32,
}
impl Ord for Candidate {
    fn cmp(&self, rhs: &Self) -> Ordering {
        self.cost.total_cmp(&rhs.cost).then(self.row.cmp(&rhs.row))
    }
}
impl PartialOrd for Candidate {
    fn partial_cmp(&self, rhs: &Self) -> Option<Ordering> {
        Some(self.cmp(rhs))
    }
}
impl PartialEq for Candidate {
    fn eq(&self, rhs: &Self) -> bool {
        self.cmp(rhs) == Ordering::Equal
    }
}
impl Eq for Candidate {}

fn keep(top: &mut BinaryHeap<Candidate>, hit: Candidate, k: usize) {
    if top.len() < k {
        top.push(hit);
    } else if top.peek().is_some_and(|v| hit < *v)
        && let Some(mut worst) = top.peek_mut()
    {
        *worst = hit;
    }
}

enum VisitSet {
    Dense(Vec<u64>),
    Sparse(RoaringBitmap),
}
impl VisitSet {
    fn new(rows: usize, budget: SearchBudget) -> Self {
        let words = rows.div_ceil(64);
        // Cap initialization work and memory independently of field size.
        // Two common 250k-row visit sets together occupy about 62 KiB.
        if words <= (budget.max_links / 4).min(16_384) {
            Self::Dense(vec![0; words])
        } else {
            Self::Sparse(RoaringBitmap::new())
        }
    }
    fn insert(&mut self, row: u32) -> bool {
        match self {
            Self::Dense(words) => {
                let word = &mut words[row as usize / 64];
                let bit = 1 << (row % 64);
                let fresh = *word & bit == 0;
                *word |= bit;
                fresh
            }
            Self::Sparse(ids) => ids.insert(row),
        }
    }
}

struct Walk<'a> {
    field: &'a DenseField,
    allowed: &'a RoaringBitmap,
    seen: VisitSet,
    bridges: VisitSet,
    query: quant::Query,
    budget: SearchBudget,
    frontier: BinaryHeap<Reverse<Candidate>>,
    beam: BinaryHeap<Candidate>,
    ef: usize,
    best: BinaryHeap<Candidate>,
    links: usize,
    scored: usize,
}
impl<'a> Walk<'a> {
    fn start(
        field: &'a DenseField,
        allowed: &'a RoaringBitmap,
        query: quant::Query,
        budget: SearchBudget,
        ef: usize,
        entries: super::routing::Entries,
        minimum: usize,
    ) -> SegmentResult<Self> {
        let mut walk = Self {
            field,
            allowed,
            seen: VisitSet::new(field.rows(), budget),
            bridges: VisitSet::new(field.rows(), budget),
            query,
            budget,
            frontier: BinaryHeap::new(),
            beam: BinaryHeap::new(),
            ef,
            best: BinaryHeap::new(),
            links: entries.links,
            scored: entries.centers,
        };
        walk.seed(entries.rows, minimum)?;
        Ok(walk)
    }
    /// Apply the complete snapshot mask before evaluating any vector distance.
    fn offer(&mut self, row: u32) -> SegmentResult<()> {
        self.offer_scored(row).map(|_| ())
    }
    fn offer_scored(&mut self, row: u32) -> SegmentResult<Option<f64>> {
        if row as usize >= self.field.rows() {
            return Err(Invalid("navigation row outside slot"));
        }
        if self.scored >= self.budget.max_scores
            || !self.seen.insert(row)
            || !self.allowed.contains(row)
        {
            return Ok(None);
        }
        let rec = self.field.record(row)?;
        let cost = self.field.cost(&self.query, row, rec)?;
        if !cost.is_finite() {
            return Err(Invalid("vector distance factors"));
        }
        let hit = Candidate { row, cost };
        self.scored += 1;
        if self.beam.len() < self.ef || self.beam.peek().is_some_and(|worst| hit < *worst) {
            keep(&mut self.beam, hit, self.ef);
            self.frontier.push(Reverse(hit));
        }
        keep(
            &mut self.best,
            hit,
            self.ef.saturating_mul(2).min(self.budget.max_rerank),
        );
        Ok(Some(cost))
    }

    /// A 64-dimensional routing centroid can lose directions in a high-dimensional
    /// FDE. Probe stratified, visible representatives in each posting cell with
    /// the full quantized query, then seed the beam from its most promising cells.
    /// Keep both score and link headroom for the subsequent ACORN/navigation walk.
    fn probe_cells(&mut self) -> SegmentResult<()> {
        let field = self.field;
        let Some(router) = &field.routing else {
            return Ok(());
        };
        let budget = self.budget.max_scores.saturating_sub(self.scored);
        if budget < 128 || router.cells() == 0 {
            return Ok(());
        }
        let cells = router.cells().min(budget / 16).max(1);
        let samples = (budget / (cells * 4)).clamp(1, 12);
        let depth = self.links + (self.budget.max_links - self.links) / 2;
        let mut quality = Vec::with_capacity(cells);
        for step in 0..cells {
            let cell = step * router.cells() / cells;
            let ids = router.members(cell)?;
            let mut best = f64::INFINITY;
            let mut next = f64::INFINITY;
            for i in 0..samples.min(ids.len()) {
                let start = i * ids.len() / samples.min(ids.len());
                let end = (i + 1) * ids.len() / samples.min(ids.len());
                for id in &ids[start..end] {
                    if self.links >= depth {
                        break;
                    }
                    self.links += 1;
                    if let Some(score) = self.offer_scored(super::navigation::target(*id))? {
                        if score < best {
                            next = best;
                            best = score;
                        } else if score < next {
                            next = score;
                        }
                        break;
                    }
                }
            }
            if best.is_finite() {
                quality.push((
                    if next.is_finite() {
                        (best + next) * 0.5
                    } else {
                        best
                    },
                    cell,
                ));
            }
            if self.links >= depth {
                break;
            }
        }
        quality.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let limit = self.budget.max_scores.saturating_sub(budget / 4);
        for (_, cell) in quality {
            for id in router.members(cell)? {
                if self.scored >= limit || self.links >= depth {
                    return Ok(());
                }
                self.links += 1;
                self.offer(super::navigation::target(*id))?;
            }
        }
        Ok(())
    }
    fn seed(&mut self, routed: Vec<u32>, minimum: usize) -> SegmentResult<()> {
        let routing_scores = self.scored;
        for row in routed {
            self.offer(row)?;
        }
        // These ranks are distinct because minimum <= the mask cardinality.
        // Even if all routed rows overlap, at most minimum selections suffice.
        for i in 0..minimum {
            if self.scored - routing_scores >= minimum {
                break;
            }
            let rank = (i as u64 * self.allowed.len() / minimum as u64) as u32;
            if let Some(row) = self.allowed.select(rank) {
                self.offer(row)?;
            }
        }
        Ok(())
    }
    fn link(&mut self, target: u32) -> SegmentResult<()> {
        self.links += 1;
        if target as usize >= self.field.rows() {
            return Err(Invalid("navigation target"));
        }
        self.offer(target)
    }
    fn expand(&mut self, row: u32, route: SearchRoute) -> SegmentResult<()> {
        let field = self.field;
        let mut pivots = [0; super::DEGREE];
        let mut pivot_count = 0;
        for first in field
            .neighbors(row)
            .take(self.budget.max_links - self.links)
        {
            self.link(first)?;
            if self.scored == self.budget.max_scores {
                return Ok(());
            }
            if route == SearchRoute::Acorn1 && self.bridges.insert(first) {
                pivots[pivot_count] = first;
                pivot_count += 1;
            }
        }
        // The transit row may be invisible; only its already-validated row
        // number and topology are used. Each pivot's links are read once.
        for &pivot in &pivots[..pivot_count] {
            for second in field
                .neighbors(pivot)
                .take(self.budget.max_links - self.links)
            {
                self.link(second)?;
                if self.scored == self.budget.max_scores {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

impl DenseField {
    fn cost(&self, query: &quant::Query, row: u32, rec: &[u8]) -> SegmentResult<f64> {
        let factor = f64::from_be_bytes(fixed(rec, 24)?);
        Ok(if self.inner_product {
            -query.dot(self.code(row), self.spec.bit_width, factor, true)
        } else {
            query.estimate(
                self.code(row),
                self.spec.bit_width,
                f64::from_be_bytes(fixed(rec, 16)?),
                factor,
                true,
            )
        })
    }
    pub(super) fn routed_starters(
        &self,
        rotated: &[f64],
        eligible: &RoaringBitmap,
        ef: usize,
        reserve: usize,
        budget: SearchBudget,
    ) -> SegmentResult<super::routing::Entries> {
        // Sparse filters need more leaves to seed disconnected components.
        // Scale entry coverage by the expected postings per visible row.
        let stride = self.rows().div_ceil(eligible.len() as usize);
        self.routed_entries(
            rotated,
            eligible,
            ef.min(48) + (stride / 2).min(64),
            (budget.max_scores - reserve).min(384 + 5 * stride.min(128)),
            (budget.max_links / 4).min(16_384),
        )
    }

    pub fn search(
        &self,
        query: &[f32],
        eligible: &RoaringBitmap,
        k: usize,
        budget: SearchBudget,
    ) -> SegmentResult<SearchResult> {
        self.search_with_ef(query, eligible, k, budget, budget.default_ef(k))
    }

    /// Tune the ANN working-set width independently of the score and link
    /// ceilings. The direct route uses the same filter and exact distance.
    pub fn search_with_ef(
        &self,
        query: &[f32],
        eligible: &RoaringBitmap,
        k: usize,
        budget: SearchBudget,
        ef_search: usize,
    ) -> SegmentResult<SearchResult> {
        if query.len() != self.spec.dim as usize
            || query.iter().any(|v| !v.is_finite())
            || eligible.max().is_some_and(|v| v as usize >= self.rows())
            || k > budget.max_scores
            || k > budget.max_rerank
            || ef_search < k
            || ef_search > budget.max_scores
        {
            return Err(Invalid("vector query, mask, or search budget"));
        }
        let count = eligible.len() as usize;
        let eligible_nodes = if self.unique_ordinals {
            count as u32
        } else {
            // Rows are sorted by (LocalOrdinal, valid_start). Multiple visible
            // intervals of a node contribute once to the section-2 selectivity.
            let mut previous = None;
            let mut nodes = 0;
            for row in eligible {
                let ordinal = self.identity(row)?.0;
                if previous != Some(ordinal) {
                    nodes += 1;
                    previous = Some(ordinal);
                }
            }
            nodes
        };
        let route = SearchRoute::for_mask(eligible_nodes, self.node_count);
        let mut result = SearchResult {
            route,
            hits: vec![],
            scored: 0,
            routing_scores: 0,
            links: 0,
            reranked: 0,
        };
        if k == 0 || count == 0 {
            return Ok(result);
        }
        let mut top = BinaryHeap::new();
        if route == SearchRoute::Direct {
            if count > budget.max_scores {
                return Err(Invalid("direct vector scan exceeds score budget"));
            }
            for row in eligible {
                keep(
                    &mut top,
                    Candidate {
                        row,
                        cost: kernels::l2(self.raw_row(row)?, query),
                    },
                    k,
                );
            }
            result.scored = count;
        } else {
            if budget.max_links == 0 {
                return Err(Invalid("navigation link budget is zero"));
            }
            let mut rotated = Vec::new();
            quant::Rotation::new(query.len(), self.spec.seed()).apply(query, &mut rotated);
            let candidates =
                self.walk_candidates(&rotated, eligible, k, ef_search, budget, &mut result)?;
            result.reranked = candidates.len();
            for (row, _) in candidates {
                keep(
                    &mut top,
                    Candidate {
                        row,
                        cost: kernels::l2(self.raw_row(row)?, query),
                    },
                    k,
                );
            }
        }
        result.hits = top
            .into_sorted_vec()
            .into_iter()
            .map(|h| (h.row, h.cost))
            .collect();
        Ok(result)
    }
    pub(super) fn walk_candidates(
        &self,
        rotated: &[f64],
        eligible: &RoaringBitmap,
        k: usize,
        ef_search: usize,
        budget: SearchBudget,
        result: &mut SearchResult,
    ) -> SegmentResult<Vec<(u32, f64)>> {
        let count = eligible.len() as usize;
        let ef = ef_search.min(count);
        let route = result.route;
        // Keep room for actual candidates and the graph walk under small
        // caller budgets. A prototype is charged as one scored vector.
        let min_starters = count.min(k.max(16)).min(budget.max_scores);
        let micro = self
            .routing
            .as_ref()
            .and_then(|r| r.micro.as_ref().map(|micro| (r, micro)))
            .filter(|(_, m)| {
                m.len() <= budget.max_scores / 4 && budget.max_scores - m.len() >= min_starters
            });
        let routed = if micro.is_some() {
            super::routing::Entries::default()
        } else {
            self.routed_starters(rotated, eligible, ef, min_starters, budget)?
        };
        result.routing_scores = routed.centers;
        let minimum = if micro.is_some() {
            0
        } else if routed.rows.is_empty() {
            min_starters
        } else {
            k.min(count)
        };
        let mut walk = Walk::start(
            self,
            eligible,
            quant::Query::new(rotated),
            budget,
            ef,
            routed,
            minimum,
        )?;
        if let Some((router, micro)) = micro {
            let mut order = Vec::with_capacity(micro.len());
            for i in 0..micro.len() {
                order.push((micro.score(i, rotated)?, i));
            }
            result.routing_scores += order.len();
            walk.scored += order.len();
            order.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            // Visit high-scoring groups first, keeping some work for graph
            // neighbors near the strongest entries. The two stages share seen.
            let reserve = (budget.max_scores / 32)
                .min(128)
                .min((budget.max_scores - walk.scored - min_starters) / 2);
            let stop = budget.max_scores - reserve;
            'groups: for (_, i) in order {
                for id in router.posting_range(micro.range(i)?)? {
                    if walk.scored >= stop || walk.links >= budget.max_links {
                        break 'groups;
                    }
                    walk.links += 1;
                    walk.offer(super::navigation::target(*id))?;
                }
            }
            if walk.best.len() < k {
                // A restrictive mask can exhaust the posting-link allowance.
                // Seed from visible row IDs while honoring the same score limit.
                walk.seed(Vec::new(), k)?;
            }
        } else if self.inner_product && self.spec.dim >= 256 {
            walk.probe_cells()?;
        }
        if route == SearchRoute::MaskedWalk && result.routing_scores != 0 {
            // Spatially ordered postings can seed only one side of a mixed
            // cell. Give the one-hop walk independent visible entry points
            // before beam convergence. Leave half the remaining scores
            // for graph expansion even under a tight caller budget.
            let strata = ef.min(64).min((budget.max_scores - walk.scored) / 2);
            for i in 0..strata {
                let rank = (2 * i + 1) as u64 * count as u64 / (2 * strata) as u64;
                if let Some(row) = eligible.select(rank as u32) {
                    walk.offer(row)?;
                }
            }
        }
        let mut restarts = 0;
        const MAX_RESTARTS: usize = 4;
        while walk.scored < budget.max_scores && walk.links < budget.max_links {
            if let Some(Reverse(entry)) = walk.frontier.pop() {
                if walk.beam.len() == ef && walk.beam.peek().is_some_and(|worst| entry > *worst) {
                    break;
                }
                walk.expand(entry.row, route)?;
            } else if walk.beam.len() < ef && restarts < MAX_RESTARTS {
                // Sample extra entry points only when disconnects prevented
                // filling the beam. Never enumerate unseen visible rows.
                let rank =
                    (count as u64 * (2 * restarts + 1) as u64 / (2 * MAX_RESTARTS) as u64) as u32;
                restarts += 1;
                if let Some(row) = eligible.select(rank) {
                    walk.offer(row)?;
                }
            } else {
                break;
            }
        }
        result.links = walk.links;
        result.scored = walk.scored;
        Ok(walk
            .best
            .into_sorted_vec()
            .into_iter()
            .map(|hit| (hit.row, hit.cost))
            .collect())
    }
    pub(super) fn quantized_candidates(
        &self,
        query: &quant::Query,
        eligible: &RoaringBitmap,
        count: usize,
    ) -> SegmentResult<Vec<(u32, f64)>> {
        const BATCH: usize = 32;
        let mut best = BinaryHeap::with_capacity(count.min(eligible.len() as usize));
        let mut rows = [0; BATCH];
        let mut codes: [&[u8]; BATCH] = [&[]; BATCH];
        let mut factors = [0.; BATCH];
        let mut norms = [0.; BATCH];
        let mut dots = [0.; BATCH];
        let mut visible = eligible.iter();
        loop {
            let mut len = 0;
            for row in visible.by_ref().take(BATCH) {
                let record = self.record(row)?;
                rows[len] = row;
                codes[len] = self.code(row);
                factors[len] = f64::from_be_bytes(fixed(record, 24)?);
                if !self.inner_product {
                    norms[len] = f64::from_be_bytes(fixed(record, 16)?);
                }
                len += 1;
            }
            if len == 0 {
                break;
            }
            query.dots(
                &codes[..len],
                self.spec.bit_width,
                &factors[..len],
                &mut dots[..len],
                true,
            );
            for i in 0..len {
                let cost = if self.inner_product {
                    -dots[i]
                } else {
                    query.squared_distance_from_dot(norms[i], dots[i])
                };
                keep(&mut best, Candidate { row: rows[i], cost }, count);
            }
        }
        Ok(best
            .into_sorted_vec()
            .into_iter()
            .map(|hit| (hit.row, hit.cost))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vector::{Block, DEGREE, VectorIndex, VectorSpec};
    use ontobase_traits::{PredId, VectorMetric};

    /// All costs tie, so these fixtures exercise traversal independently of
    /// quantization error and approximate graph construction.
    fn graph_field(n: u32, connected: bool) -> VectorIndex {
        let spec = VectorSpec {
            predicate: PredId::new(1),
            model_id: 17,
            dim: 1,
            bit_width: 1,
            metric: VectorMetric::SquaredL2,
        };
        let mut meta = Vec::new();
        meta.extend(spec.predicate.to_be_bytes());
        meta.extend(spec.model_id.to_be_bytes());
        meta.extend(spec.dim.to_be_bytes());
        meta.extend([1, 1, 1, 1]);
        meta.extend(n.to_be_bytes());
        meta.extend(spec.seed().to_be_bytes());
        meta.extend(1u32.to_be_bytes());
        let mut rows = Vec::new();
        let mut nav = Vec::new();
        for row in 0..n {
            rows.extend(row.to_be_bytes());
            rows.extend([0; 28]);
            for slot in 1..=DEGREE {
                let dest = if connected {
                    (row + slot as u32) % n
                } else {
                    row
                };
                nav.extend(dest.to_be_bytes());
            }
        }
        let block = |kind, count, bytes: Vec<u8>| Block {
            kind,
            count,
            bytes: bytes.into(),
        };
        let index = VectorIndex::decode(
            n,
            block(Block::VECTOR_META, 1, meta),
            [
                block(Block::VECTOR_ROWS, n as usize, rows),
                block(Block::VECTOR_CODES, n as usize, vec![0; n as usize]),
                block(Block::VECTOR_NAVIGATION, n as usize, nav),
                block(Block::VECTOR_F32, n as usize, vec![0; n as usize * 4]),
            ],
        )
        .unwrap();
        index.validate().unwrap();
        index
    }

    #[test]
    fn beam_converges_before_the_visit_limit_on_both_graph_routes() {
        let index = graph_field(8192, true);
        let f = index.fields().next().unwrap();
        for (count, route) in [(2048, SearchRoute::Acorn1), (4096, SearchRoute::MaskedWalk)] {
            let mask = RoaringBitmap::from_iter(0..count);
            let result = f
                .search(&[0.0], &mask, 10, SearchBudget::default())
                .unwrap();
            assert_eq!(result.route, route);
            assert_eq!(result.hits, (0..10).map(|id| (id, 0.)).collect::<Vec<_>>());
            assert_eq!(result.routing_scores, 0);
            assert!(result.scored < 150 && result.links < 4096);
        }
    }

    #[test]
    fn disconnected_mask_uses_bounded_restarts() {
        let index = graph_field(8192, false);
        let mask = RoaringBitmap::from_iter(0..2048);
        let f = index.fields().next().unwrap();
        let result = f.search(&[0.], &mask, 10, SearchBudget::default()).unwrap();
        assert_eq!(result.route, SearchRoute::Acorn1);
        assert_eq!(result.hits.len(), 10);
        assert!(result.scored <= 20);
    }

    #[test]
    fn partial_routing_still_returns_k_distinct_rows_under_tight_budgets() {
        let index = graph_field(8192, true);
        let f = index.fields().next().unwrap();
        let mask = RoaringBitmap::from_iter((0..8192).step_by(4));
        // The one discovered entry overlaps the first fallback rank. Routing
        // has exhausted its link budget and left exactly k row evaluations.
        let budget = SearchBudget {
            max_scores: 37,
            max_links: 4,
            max_rerank: 32,
        };
        let routed = crate::vector::routing::Entries {
            rows: vec![0],
            centers: 5,
            links: 4,
        };
        let walk = Walk::start(
            f,
            &mask,
            quant::Query::new(&[0.; 8]),
            budget,
            32,
            routed,
            32,
        )
        .unwrap();
        assert_eq!(walk.scored, budget.max_scores);
        let hits = walk.best.into_sorted_vec();
        assert_eq!(hits.len(), 32);
        assert!(hits.windows(2).all(|hits| hits[0].row < hits[1].row));
        assert!(hits.iter().all(|hit| mask.contains(hit.row)));
    }
}
