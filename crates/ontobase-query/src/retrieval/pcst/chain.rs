//! Optional, schema-guided selection on a fully authorized, single-instant graph.
use super::*;
use std::cmp::Ordering;

const DEPTH: usize = 8;
const WIDTH: usize = 32;
const ALTERNATIVES: usize = 2;

/// Traverse a disclosed predicate in or against its stated direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DirectedPredicate {
    Forward(PredId),
    Reverse(PredId),
}

/// An ordered hint from the question and the caller-visible schema. A type
/// constraint must be witnessed by an additional forward edge (e.g. rdf:type)
/// in this same graph. That edge costs one hop and is included in the proof.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EvidenceGoal {
    pub steps: Vec<DirectedPredicate>,
    pub terminal_type: Option<(PredId, NodeId)>,
}

/// Empty goals delegate to the existing PCST objective. This plan never
/// changes which nodes are authorized, nor does it add any new seed.
#[derive(Debug, Clone)]
pub struct RetrievalPlanV2 {
    pub max_depth: usize,
    pub beam_width: usize,
    pub goals: Vec<EvidenceGoal>,
}

impl Default for RetrievalPlanV2 {
    fn default() -> Self {
        Self {
            max_depth: 4,
            beam_width: WIDTH,
            goals: Vec::new(),
        }
    }
}

/// The context is canonical NDJSON. A separate packing order lists the edges
/// of each accepted path in traversal order, with SPO in its original direction.
/// Consumers using another tokenizer should first pack whole paths (deduplicating
/// shared prefixes), then fit other connected records. No metadata here grants
/// permission to omit witnesses or to charge fewer tokens for the context.
#[derive(Debug, PartialEq, Eq)]
pub struct EvidenceTree {
    pub context: ContextTree,
    pub chains: Vec<Vec<(NodeId, PredId, NodeId)>>,
}

impl EvidenceTree {
    fn plain(mut context: ContextTree) -> Self {
        if context.status == PcstStatus::Optimal {
            context.status = PcstStatus::Feasible;
        }
        Self {
            context,
            chains: Vec::new(),
        }
    }
}

// Paths are small fixed arrays. The two frontiers and the completed list
// are allocated once under a pool reservation; no per-extension allocation.
#[derive(Clone, Copy)]
struct Path {
    nodes: [usize; DEPTH + 1],
    edges: [usize; DEPTH],
    len: usize,
    pending: u32,
    done: u32,
    completes_here: bool,
    typed: u32,
    hubs: usize,
    cost: usize,
    prize: u64,
}

impl Path {
    fn start(root: usize, goals: usize) -> Self {
        Self {
            nodes: [root; DEPTH + 1],
            edges: [0; DEPTH],
            len: 0,
            pending: u32::MAX >> (WIDTH - goals),
            done: 0,
            completes_here: false,
            typed: 0,
            hubs: 0,
            cost: 0,
            prize: 0,
        }
    }

    fn end(&self) -> usize {
        self.nodes[self.len]
    }

    // Highest priority compares first. Edge order is canonical visible SPO.
    fn order(&self, other: &Self) -> Ordering {
        let key = |p: &Self| {
            (
                p.done.count_ones(),
                p.len,
                p.typed.count_ones(),
                Reverse(p.hubs),
            )
        };
        key(other)
            .cmp(&key(self))
            .then_with(|| {
                (u128::from(other.prize) * self.cost as u128)
                    .cmp(&(u128::from(self.prize) * other.cost as u128))
            })
            .then_with(|| self.edges[..self.len].cmp(&other.edges[..other.len]))
    }

    fn keep(self, paths: &mut Vec<Self>, bound: usize) {
        let pos = paths.partition_point(|p| p.order(&self) == Ordering::Less);
        if pos == bound {
            return;
        }
        let mut count = 0;
        let mut discard = None;
        for (i, p) in paths.iter().enumerate() {
            if p.end() == self.end() {
                count += 1;
                if count == ALTERNATIVES {
                    if i < pos {
                        return;
                    }
                    discard = Some(i);
                    break;
                }
            }
        }
        if let Some(i) = discard {
            paths.remove(i);
        } else if paths.len() == bound {
            paths.pop();
        }
        paths.insert(pos, self);
    }

    fn extend(
        &self,
        graph: &RetrievalGraph,
        goals: &[&EvidenceGoal],
        prizes: &[u64],
        pair: (usize, usize),
        budget: usize,
        meter: &mut Meter,
    ) -> Result<Option<Self>> {
        meter.visit(1 + self.pending.count_ones() as usize)?;
        let (to, e) = pair;
        if self.nodes[..=self.len].contains(&to) {
            return Ok(None);
        }
        let edge = &graph.edges[e];
        let forward = edge.ends[0] == self.end();
        let step = if forward {
            DirectedPredicate::Forward(edge.predicate)
        } else {
            DirectedPredicate::Reverse(edge.predicate)
        };
        let mut next = *self;
        next.cost = next
            .cost
            .saturating_add(count_tokens(&edge.line))
            .saturating_add(count_tokens(&graph.nodes[to].line));
        if next.cost > budget {
            return Ok(None);
        }
        next.pending = 0;
        let mut pending = self.pending;
        while pending != 0 {
            let i = pending.trailing_zeros() as usize;
            let bit = 1 << i;
            pending ^= bit;
            let goal = goals[i];
            if let Some(&wanted) = goal.steps.get(self.len) {
                if step == wanted {
                    if self.len + 1 == goal.steps.len() && goal.terminal_type.is_none() {
                        next.done |= bit;
                    } else {
                        next.pending |= bit;
                    }
                }
            } else if forward && goal.terminal_type == Some((edge.predicate, graph.nodes[to].id)) {
                next.done |= bit;
                next.typed |= bit;
            }
        }
        if next.pending == 0 && next.done == self.done {
            return Ok(None);
        }
        next.completes_here = next.done != self.done;
        next.edges[self.len] = e;
        next.len += 1;
        next.nodes[next.len] = to;
        next.prize += prizes[to];
        next.hubs = next
            .hubs
            .saturating_add(graph.adjacency[to].len().saturating_sub(2));
        Ok(Some(next))
    }
}

impl RetrievalGraph {
    /// Select a single rooted tree, preferring complete schema paths and
    /// retaining the original PPR prize for comparison. Every traversable edge
    /// already has a witness valid at ctx.snapshot.valid_at. Authorization
    /// and temporal intersection cannot be widened at this stage.
    pub fn retrieve_evidence(
        &self,
        root: NodeId,
        ranking: &PprRanking,
        max_tokens: usize,
        plan: &RetrievalPlanV2,
    ) -> Result<EvidenceTree> {
        if !Arc::ptr_eq(&self.identity, &ranking.identity) {
            return Err(Error::PermissionDenied);
        }
        if !(1..=DEPTH).contains(&plan.max_depth)
            || !(1..=WIDTH).contains(&plan.beam_width)
            || plan.goals.len() > WIDTH
            || plan.goals.iter().any(|g| {
                let n = g
                    .steps
                    .len()
                    .saturating_add(usize::from(g.terminal_type.is_some()));
                n == 0 || n > plan.max_depth
            })
        {
            return Err(invalid(
                "retrieval plan",
                "depth 1..8, width 1..32, at most 32 nonempty paths",
            ));
        }
        if plan.goals.is_empty() {
            return self
                .pcst(root, ranking, max_tokens)
                .map(EvidenceTree::plain);
        }
        let Ok(start) = self.nodes.binary_search_by_key(&root, |n| n.id) else {
            return Ok(EvidenceTree::plain(ContextTree::empty(
                PcstStatus::NoLegalConnected,
            )));
        };
        let at = self
            .ctx
            .snapshot
            .valid_at
            .ok_or_else(|| invalid("PCST", "missing common instant"))?;
        let header =
            json!({"root":number(root), "at":at.0, "tokenizer":TOKENIZER}).to_string() + "\n";
        let cost = count_tokens(&header).saturating_add(count_tokens(&self.nodes[start].line));
        if cost > max_tokens {
            return Ok(EvidenceTree::plain(ContextTree::empty(
                PcstStatus::RootOverBudget,
            )));
        }
        let capacity = plan.beam_width * plan.max_depth;
        // frontier, next, completed; retained goal refs and up to 32 chains of
        // eight SPOs, plus the normal PCST workspace and the committed prefix.
        let overhead = (2 * plan.beam_width + capacity) * size_of::<Path>()
            + WIDTH * (128 + DEPTH * size_of::<(NodeId, PredId, NodeId)>());
        let workspace = self
            .nodes
            .len()
            .saturating_mul(352)
            .saturating_add(self.edges.len().saturating_mul(96))
            .saturating_add(overhead);
        let mut meter = self.meter(workspace)?;
        limit(
            meter.epoch,
            "retrieval chain depth",
            plan.max_depth,
            meter.budget.max_depth,
        )?;
        meter.visit(self.nodes.len().saturating_add(plan.goals.len()))?;
        let prizes: Vec<_> = ranking
            .mass
            .iter()
            .map(|&p| (p * PRIZE_SCALE as f64).round() as u64)
            .collect();
        let mut goals: Vec<_> = plan.goals.iter().collect();
        goals.sort_unstable();
        goals.dedup();
        let mut layer = Vec::with_capacity(plan.beam_width);
        let mut next = Vec::with_capacity(plan.beam_width);
        let mut completed = Vec::with_capacity(capacity);
        layer.push(Path::start(start, goals.len()));
        for _ in 0..plan.max_depth {
            next.clear();
            for path in &layer {
                if path.pending != 0 {
                    for &pair in &self.adjacency[path.end()] {
                        if let Some(extended) =
                            path.extend(self, &goals, &prizes, pair, max_tokens - cost, &mut meter)?
                        {
                            extended.keep(&mut next, plan.beam_width);
                        }
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            for candidate in &next {
                if candidate.completes_here {
                    candidate.keep(&mut completed, capacity);
                }
            }
            std::mem::swap(&mut layer, &mut next);
        }
        let mut base = Selection {
            nodes: vec![start],
            edges: vec![],
            cost,
            prize: prizes[start],
        };
        let mut chains = Vec::with_capacity(goals.len());
        let mut parent = vec![None; self.nodes.len()];
        let mut rewarded = 0u32;
        loop {
            let mut best: Option<Path> = None;
            for &path in &completed {
                meter.visit(path.len)?;
                let mut offer = path;
                offer.done &= !rewarded;
                if offer.done == 0 {
                    continue;
                }
                offer.typed &= !rewarded;
                offer.cost = 0;
                offer.prize = 0;
                offer.hubs = 0;
                let mut legal = true;
                for i in 0..path.len {
                    let node = path.nodes[i + 1];
                    let e = path.edges[i];
                    if let Some(existing) = parent[node] {
                        if existing != e {
                            legal = false;
                            break;
                        }
                        continue;
                    }
                    offer.cost = offer
                        .cost
                        .saturating_add(count_tokens(&self.edges[e].line))
                        .saturating_add(count_tokens(&self.nodes[node].line));
                    offer.prize += prizes[node];
                    offer.hubs = offer
                        .hubs
                        .saturating_add(self.adjacency[node].len().saturating_sub(2));
                }
                if legal
                    && offer.cost <= max_tokens - base.cost
                    && best.as_ref().is_none_or(|p| offer.order(p).is_lt())
                {
                    best = Some(offer);
                }
            }
            let Some(path) = best else { break };
            rewarded |= path.done;
            let mut chain = Vec::with_capacity(path.len);
            for i in 0..path.len {
                let node = path.nodes[i + 1];
                let e = path.edges[i];
                let edge = &self.edges[e];
                let [s, o] = edge.ends;
                chain.push((self.nodes[s].id, edge.predicate, self.nodes[o].id));
                if parent[node].is_none() {
                    parent[node] = Some(e);
                    base.nodes.push(node);
                    base.edges.push(e);
                }
            }
            chains.push(chain);
            base.cost += path.cost;
            base.prize += path.prize;
        }
        // Never sacrifice a committed chain while filling the remaining space.
        let selected = if chains.is_empty() && self.nodes.len() <= EXACT_NODES {
            self.exact(base, &prizes, max_tokens, &mut meter)?
        } else {
            self.grow(base, &prizes, max_tokens, &mut meter)?
        };
        let context = self.serialize_tree(
            selected,
            PcstStatus::Feasible,
            &header,
            at,
            max_tokens,
            &mut meter,
        )?;
        Ok(EvidenceTree { context, chains })
    }
}
