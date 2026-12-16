use super::*;
use serde_json::json;
use std::{cmp::Reverse, collections::BinaryHeap};
mod chain;
pub use chain::{DirectedPredicate, EvidenceGoal, EvidenceTree, RetrievalPlanV2};

/// A lossless 256-symbol byte vocabulary. Includes whitespace, quoting,
/// punctuation and multi-byte UTF-8 without model-dependent normalization.
pub const TOKENIZER: &str = "ontobase-utf8-byte-v1";
pub fn count_tokens(text: &str) -> usize {
    text.len()
}
const EXACT_NODES: usize = 12;
/// Rank probabilities are mapped to deterministic integral prizes.
pub const PRIZE_SCALE: u64 = 1_000_000_000_000;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PcstStatus {
    Optimal,
    Feasible,
    RootOverBudget,
    NoLegalConnected,
}
#[derive(Debug, PartialEq, Eq)]
pub struct ContextTree {
    pub status: PcstStatus,
    pub nodes: Vec<NodeId>,
    /// Canonical NDJSON including all structure, passage text and proof records.
    pub text: String,
    pub tokens: usize,
    pub prize: u64,
    pub valid: Option<ValidInterval>,
}
impl ContextTree {
    fn empty(status: PcstStatus) -> Self {
        Self {
            status,
            nodes: Vec::new(),
            text: String::new(),
            tokens: 0,
            prize: 0,
            valid: None,
        }
    }
}

#[derive(Clone)]
struct Selection {
    nodes: Vec<usize>,
    edges: Vec<usize>,
    cost: usize,
    prize: u64,
}
impl Selection {
    fn better(&self, best: &Self) -> bool {
        self.prize > best.prize || (self.prize == best.prize && self.cost < best.cost)
    }
}
struct Components(Vec<usize>);
impl Components {
    fn find(&mut self, mut a: usize) -> usize {
        while a != self.0[a] {
            self.0[a] = self.0[self.0[a]];
            a = self.0[a];
        }
        a
    }
    fn join(&mut self, a: usize, b: usize) -> bool {
        let (a, b) = (self.find(a), self.find(b));
        if a == b {
            false
        } else {
            self.0[a] = b;
            true
        }
    }
}

/// A uniform-cost layer is sorted only once. Each relaxation adds non-empty
/// records, so it cannot change the layer being consumed. Fall back to the
/// ordinary heap on the first mixed-cost frontier. Both queues yield the same
/// ordered (distance, node) sequence and preserve equal-cost parent choice.
#[derive(Default)]
struct Frontier {
    layer: Vec<usize>,
    layer_cost: usize,
    next: Vec<usize>,
    next_cost: usize,
    mixed: Option<BinaryHeap<Reverse<(usize, usize)>>>,
}
impl Frontier {
    fn push(&mut self, cost: usize, node: usize) {
        if let Some(heap) = &mut self.mixed {
            heap.push(Reverse((cost, node)));
        } else if self.next.is_empty() || self.next_cost == cost {
            self.next_cost = cost;
            self.next.push(node);
        } else {
            let mut heap = BinaryHeap::with_capacity(self.next.len() + 1);
            for n in self.next.drain(..) {
                heap.push(Reverse((self.next_cost, n)));
            }
            heap.push(Reverse((cost, node)));
            self.mixed = Some(heap);
        }
    }
    fn pop(&mut self) -> Option<(usize, usize)> {
        if self.layer.is_empty() {
            if let Some(heap) = &mut self.mixed {
                return heap.pop().map(|Reverse(pair)| pair);
            }
            std::mem::swap(&mut self.layer, &mut self.next);
            self.layer_cost = self.next_cost;
            self.layer.sort_unstable_by(|a, b| b.cmp(a));
        }
        self.layer.pop().map(|node| (self.layer_cost, node))
    }
}

#[test]
fn sorted_frontier_preserves_heap_order_when_costs_diverge() {
    for mixed_at in [0, 3, 7, 99] {
        let mut heap = BinaryHeap::new();
        let mut frontier = Frontier::default();
        for i in [42, 3, 123, 1] {
            frontier.push(0, i);
            heap.push(Reverse((0, i)));
        }
        let mut counter = 0;
        while let Some(Reverse((d, node))) = heap.pop() {
            assert_eq!(frontier.pop(), Some((d, node)));
            if counter < 32 {
                for k in 1..=3 {
                    let weight = if counter == mixed_at { k } else { 2 };
                    let to = (node * 17 + k) % 47;
                    frontier.push(d + weight, to);
                    heap.push(Reverse((d + weight, to)));
                }
            }
            counter += 1;
        }
        assert_eq!(frontier.pop(), None);
    }
}

impl RetrievalGraph {
    pub fn pcst(
        &self,
        root: NodeId,
        ranking: &PprRanking,
        max_tokens: usize,
    ) -> Result<ContextTree> {
        self.pcst_format(root, ranking, max_tokens, false)
    }

    /// Project the wire representation before optimizing serialized token costs.
    pub fn pcst_wire(
        mut self,
        root: NodeId,
        ranking: &PprRanking,
        max_tokens: usize,
        proofs: bool,
    ) -> Result<ContextTree> {
        for line in self
            .nodes
            .iter_mut()
            .map(|n| &mut n.line)
            .chain(self.edges.iter_mut().map(|e| &mut e.line))
        {
            let mut value: serde_json::Value = serde_json::from_str(line)
                .map_err(|_| invalid("context", "invalid graph record"))?;
            wire_record(&mut value, proofs)?;
            *line = value.to_string() + "\n";
        }
        self.pcst_format(root, ranking, max_tokens, true)
    }
    fn pcst_format(
        &self,
        root: NodeId,
        ranking: &PprRanking,
        max_tokens: usize,
        wire: bool,
    ) -> Result<ContextTree> {
        if !Arc::ptr_eq(&self.identity, &ranking.identity) {
            return Err(Error::PermissionDenied);
        }
        let Ok(start) = self.nodes.binary_search_by_key(&root, |n| n.id) else {
            return Ok(ContextTree::empty(PcstStatus::NoLegalConnected));
        };
        let at = self
            .ctx
            .snapshot
            .valid_at
            .ok_or_else(|| invalid("PCST", "missing common instant"))?;
        let header=if wire {json!({"root":format!("{:016x}",number(root)),"at":at.0.to_string(),"tokenizer":TOKENIZER})}
        else {json!({"root":number(root), "at":at.0, "tokenizer":TOKENIZER})}.to_string()+"\n";
        let cost = count_tokens(&header).saturating_add(count_tokens(&self.nodes[start].line));
        if cost > max_tokens {
            return Ok(ContextTree::empty(PcstStatus::RootOverBudget));
        }
        let workspace = self
            .nodes
            .len()
            .saturating_mul(320)
            .saturating_add(self.edges.len().saturating_mul(96));
        let mut meter = self.meter(workspace)?;
        let prizes: Vec<_> = ranking
            .mass
            .iter()
            .map(|&p| (p * PRIZE_SCALE as f64).round() as u64)
            .collect();
        let base = Selection {
            nodes: vec![start],
            edges: Vec::new(),
            cost,
            prize: prizes[start],
        };
        let (selected, status) = if self.nodes.len() <= EXACT_NODES {
            (
                self.exact(base, &prizes, max_tokens, &mut meter)?,
                PcstStatus::Optimal,
            )
        } else {
            (
                self.grow(base, &prizes, max_tokens, &mut meter)?,
                PcstStatus::Feasible,
            )
        };
        self.serialize_tree(selected, status, &header, at, max_tokens, &mut meter)
    }

    fn serialize_tree(
        &self,
        mut selected: Selection,
        status: PcstStatus,
        header: &str,
        at: TimestampNs,
        max_tokens: usize,
        meter: &mut Meter,
    ) -> Result<ContextTree> {
        meter.memory.try_grow(selected.cost).map_err(pool_error)?;
        selected.nodes.sort_unstable();
        selected.edges.sort_unstable();
        let mut text = String::with_capacity(selected.cost);
        text.push_str(header);
        for &n in &selected.nodes {
            text.push_str(&self.nodes[n].line);
        }
        for &e in &selected.edges {
            text.push_str(&self.edges[e].line);
        }
        let tokens = count_tokens(&text);
        if tokens != selected.cost || tokens > max_tokens {
            return Err(invalid("PCST serialization", "token cost invariant failed"));
        }
        meter.visit(0)?;
        Ok(ContextTree {
            status,
            nodes: selected.nodes.iter().map(|&n| self.nodes[n].id).collect(),
            text,
            tokens,
            prize: selected.prize,
            valid: Some(ValidInterval::at(at)),
        })
    }

    /// For a fixed node set the node prizes and record costs are fixed. Its
    /// cheapest legal connecting edges are precisely a minimum spanning tree.
    fn exact(
        &self,
        base: Selection,
        prizes: &[u64],
        budget: usize,
        meter: &mut Meter,
    ) -> Result<Selection> {
        let n = self.nodes.len();
        let mut order: Vec<usize> = (0..self.edges.len()).collect();
        order.sort_by_key(|&e| (count_tokens(&self.edges[e].line), e));
        let root = base.nodes[0];
        let mut best = base.clone();
        for mask in 1usize..(1usize << n) {
            if mask & (1 << root) == 0 {
                continue;
            }
            meter.visit(n)?;
            let mut selection = base.clone();
            for (i, &prize) in prizes.iter().enumerate() {
                if i != root && mask & (1 << i) != 0 {
                    selection.nodes.push(i);
                    selection.prize += prize;
                    selection.cost = selection
                        .cost
                        .saturating_add(count_tokens(&self.nodes[i].line));
                }
            }
            if selection.cost > budget || !selection.better(&best) {
                continue;
            }
            let mut forest = Components((0..n).collect());
            for &index in &order {
                meter.visit(1)?;
                let e = &self.edges[index];
                let [a, b] = e.ends;
                if mask & (1 << a) != 0 && mask & (1 << b) != 0 && forest.join(a, b) {
                    selection.cost = selection.cost.saturating_add(count_tokens(&e.line));
                    selection.edges.push(index);
                    if selection.cost > budget || selection.edges.len() + 1 == selection.nodes.len()
                    {
                        break;
                    }
                }
            }
            if selection.cost <= budget
                && selection.edges.len() + 1 == selection.nodes.len()
                && selection.better(&best)
            {
                best = selection;
            }
        }
        Ok(best)
    }

    /// Repeatedly connect the best marginal-prize-per-token path. Multi-source
    /// Dijkstra charges each new node (including its passage) and edge once.
    /// Keep the best single rooted path too, so an inexpensive early branch
    /// cannot crowd out a better high-prize terminal behind Steiner vertices.
    fn grow(
        &self,
        base: Selection,
        prizes: &[u64],
        budget: usize,
        meter: &mut Meter,
    ) -> Result<Selection> {
        let n = self.nodes.len();
        let mut chosen = vec![false; n];
        for &node in &base.nodes {
            chosen[node] = true;
        }
        let mut current = base.clone();
        let mut best = base;
        loop {
            meter.visit(n)?;
            let mut dist = vec![usize::MAX; n];
            let mut gain = vec![0u64; n];
            let mut parent = vec![None; n];
            let mut queue = Frontier::default();
            for &i in &current.nodes {
                dist[i] = 0;
                queue.push(0, i);
            }
            while let Some((d, from)) = queue.pop() {
                if d != dist[from] {
                    meter.visit(1)?;
                    continue;
                }
                // The same one pop and degree visits, batched before work.
                meter.visit(1 + self.adjacency[from].len())?;
                for &(to, e) in &self.adjacency[from] {
                    if chosen[to] {
                        continue;
                    }
                    let cost = d
                        .saturating_add(count_tokens(&self.edges[e].line))
                        .saturating_add(count_tokens(&self.nodes[to].line));
                    if cost <= budget - current.cost && cost < dist[to] {
                        dist[to] = cost;
                        gain[to] = gain[from] + prizes[to];
                        parent[to] = Some((from, e));
                        queue.push(cost, to);
                    }
                }
            }
            let candidates = (0..n).filter(|&i| parent[i].is_some() && gain[i] > 0);
            let mut density = None;
            let mut top = None;
            for i in candidates {
                if density.is_none_or(|j: usize| {
                    u128::from(gain[i]) * dist[j] as u128 > u128::from(gain[j]) * dist[i] as u128
                }) {
                    density = Some(i);
                }
                if top.is_none_or(|j: usize| {
                    (gain[i], Reverse(dist[i])) > (gain[j], Reverse(dist[j]))
                }) {
                    top = Some(i);
                }
            }
            let Some(terminal) = density else { break };
            let attach = |mut i: usize, out: &mut Selection, meter: &mut Meter| -> Result<()> {
                out.cost += dist[i];
                out.prize += gain[i];
                while let Some((from, e)) = parent[i] {
                    meter.visit(1)?;
                    out.nodes.push(i);
                    out.edges.push(e);
                    i = from;
                }
                Ok(())
            };
            if let Some(t) = top
                && (current.prize + gain[t] > best.prize
                    || (current.prize + gain[t] == best.prize
                        && current.cost + dist[t] < best.cost))
            {
                best = current.clone();
                attach(t, &mut best, meter)?;
            }
            let prior = current.nodes.len();
            attach(terminal, &mut current, meter)?;
            for &i in &current.nodes[prior..] {
                chosen[i] = true;
            }
        }
        Ok(if current.better(&best) { current } else { best })
    }
}
/// Return the worst trust of a disclosed proof before optionally omitting its tree.
fn wire_record(value: &mut serde_json::Value, proofs: bool) -> Result<u64> {
    use serde_json::Value;
    let mut tier = 0;
    match value {
        Value::Array(items) => {
            for item in items {
                tier = tier.max(wire_record(item, proofs)?);
            }
        }
        Value::Object(object) => {
            for (key, field) in object.iter_mut() {
                match key.as_str() {
                    "trust" => {
                        tier = tier.max(field.as_u64().unwrap_or_default());
                    }
                    "node" | "stated" | "predicate" => {
                        if let Some(n) = field.as_u64() {
                            *field = Value::String(if key == "predicate" {
                                format!("{n:08x}")
                            } else {
                                format!("{n:016x}")
                            });
                        }
                    }
                    "edge" | "triple" | "conclusion" => {
                        if let Some(values) = field.as_array_mut() {
                            for (index, slot) in values.iter_mut().enumerate() {
                                if let Some(n) = slot.as_u64() {
                                    *slot = Value::String(if index == 1 {
                                        format!("{n:08x}")
                                    } else {
                                        format!("{n:016x}")
                                    });
                                }
                            }
                        }
                    }
                    _ => {
                        tier = tier.max(wire_record(field, proofs)?);
                    }
                }
            }
            if object.contains_key("proof") {
                object.insert(
                    "trust_tier".into(),
                    json!(match tier {
                        0 => "system_verified",
                        1 => "user_direct",
                        _ => "external_untrusted",
                    }),
                );
                if !proofs {
                    object.remove("proof");
                }
            }
        }
        _ => {}
    }
    Ok(tier)
}
