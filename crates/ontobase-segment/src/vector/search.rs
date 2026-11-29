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
    /// Maximum exact (direct route) or quantized distance evaluations.
    pub max_scores: usize,
    /// Includes all inspected one- and two-hop graph links.
    pub max_links: usize,
    /// Maximum quantized candidates to re-read at full precision.
    pub max_rerank: usize,
}
impl Default for SearchBudget {
    fn default() -> Self {
        // High-recall service profile. Limits apply to each immutable field in
        // one OSEG; only quantized scores use the larger allowance on ANN routes.
        Self {
            max_scores: 262_144,
            max_links: 16_777_216,
            max_rerank: 512,
        }
    }
}
impl SearchBudget {
    /// Tighter interactive latency profile. On weakly clustered embeddings the
    /// navigation budget can expire before reaching the true nearest points.
    pub fn low_latency() -> Self {
        Self {
            max_scores: 16_384,
            max_links: 2_000_000,
            max_rerank: 512,
        }
    }
}

#[derive(Debug)]
pub struct SearchResult {
    pub route: SearchRoute,
    pub hits: Vec<(u32, f64)>,
    pub scored: usize,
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

struct Walk<'a> {
    field: &'a DenseField,
    allowed: &'a RoaringBitmap,
    seen: RoaringBitmap,
    bridges: RoaringBitmap,
    query: quant::Query,
    budget: SearchBudget,
    frontier: BinaryHeap<Reverse<Candidate>>,
    best: BinaryHeap<Candidate>,
    links: usize,
}
impl Walk<'_> {
    /// Apply the complete snapshot mask before evaluating any vector distance.
    fn offer(&mut self, row: u32) -> SegmentResult<()> {
        if self.seen.len() as usize >= self.budget.max_scores
            || !self.allowed.contains(row)
            || !self.seen.insert(row)
        {
            return Ok(());
        }
        let rec = self.field.record(row)?;
        let cost = self.query.estimate(
            self.field.code(row),
            self.field.spec.bit_width,
            f64::from_be_bytes(fixed(rec, 16)?),
            f64::from_be_bytes(fixed(rec, 24)?),
            true,
        );
        if !cost.is_finite() {
            return Err(Invalid("vector distance factors"));
        }
        let hit = Candidate { row, cost };
        self.frontier.push(Reverse(hit));
        keep(&mut self.best, hit, self.budget.max_rerank);
        Ok(())
    }
    fn link(&mut self, target: u32) -> SegmentResult<bool> {
        if self.links == self.budget.max_links || self.seen.len() as usize == self.budget.max_scores
        {
            return Ok(false);
        }
        self.links += 1;
        if target as usize >= self.field.rows() {
            return Err(Invalid("navigation target"));
        }
        self.offer(target)?;
        Ok(true)
    }
    fn expand(&mut self, row: u32, route: SearchRoute) -> SegmentResult<()> {
        let field = self.field;
        for first in field.neighbors(row) {
            if !self.link(first)? {
                break;
            }
        }
        if route == SearchRoute::Acorn1 {
            // ACORN-1's virtual predicate subgraph expands the full two-hop
            // neighborhood even when an intermediate row itself is invisible.
            for first in field.neighbors(row) {
                if self.links == self.budget.max_links
                    || self.seen.len() as usize == self.budget.max_scores
                {
                    break;
                }
                if first as usize >= field.rows() {
                    return Err(Invalid("navigation target"));
                }
                // A transit row's immutable adjacency and the query's filter
                // are fixed. Revisiting it cannot reveal another visible row.
                if !self.bridges.insert(first) {
                    continue;
                }
                for second in field.neighbors(first) {
                    if !self.link(second)? {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }
}

impl DenseField {
    pub fn search(
        &self,
        query: &[f32],
        eligible: &RoaringBitmap,
        k: usize,
        budget: SearchBudget,
    ) -> SegmentResult<SearchResult> {
        if query.len() != self.spec.dim as usize
            || query.iter().any(|v| !v.is_finite())
            || eligible.max().is_some_and(|v| v as usize >= self.rows())
            || k > budget.max_scores
            || k > budget.max_rerank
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
            let mut walk = Walk {
                field: self,
                allowed: eligible,
                seen: RoaringBitmap::new(),
                bridges: RoaringBitmap::new(),
                query: quant::Query::new(&rotated),
                budget,
                frontier: BinaryHeap::new(),
                best: BinaryHeap::new(),
                links: 0,
            };
            let entries = count.min(16).min(budget.max_scores);
            for i in 0..entries {
                if let Some(row) = eligible.select((i * count / entries) as u32) {
                    walk.offer(row)?;
                }
            }
            let mut restarts = eligible.iter();
            while (walk.seen.len() as usize) < count.min(budget.max_scores)
                && walk.links < budget.max_links
            {
                if let Some(Reverse(entry)) = walk.frontier.pop() {
                    walk.expand(entry.row, route)?;
                } else if let Some(row) = restarts.find(|row| !walk.seen.contains(*row)) {
                    // Filtering can disconnect the predicate subgraph. Restart
                    // from a still-unvisited visible row under the same budgets.
                    walk.offer(row)?;
                } else {
                    break;
                }
            }
            result.links = walk.links;
            result.scored = walk.seen.len() as usize;
            result.reranked = walk.best.len();
            for hit in walk.best {
                let row = hit.row;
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
}
