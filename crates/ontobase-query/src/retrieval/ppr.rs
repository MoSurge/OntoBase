use super::*;

#[derive(Debug, Copy, Clone)]
pub struct PprOptions {
    /// Probability of traversing an edge. Remaining mass restarts at the seeds.
    pub damping: f64,
    pub tolerance: f64,
    pub max_iterations: usize,
}
impl Default for PprOptions {
    fn default() -> Self {
        Self {
            damping: 0.5,
            tolerance: 1e-9,
            max_iterations: 128,
        }
    }
}
pub struct PprRanking {
    _resident: MemoryReservation,
    pub(super) identity: Arc<()>,
    pub(super) mass: Vec<f64>,
    scores: Vec<(NodeId, f64)>,
}
impl PprRanking {
    pub fn scores(&self) -> &[(NodeId, f64)] {
        &self.scores
    }
}
impl RetrievalGraph {
    /// Push mass through the authorized bidirectional adjacency. Parallel
    /// predicates are separate transitions; alternative proofs of one logical
    /// edge never increase its transition weight.
    pub fn ppr(&self, options: PprOptions) -> Result<PprRanking> {
        if !(0.0..1.0).contains(&options.damping)
            || !options.tolerance.is_finite()
            || options.tolerance <= 0.0
            || options.max_iterations == 0
        {
            return Err(invalid(
                "PPR",
                "invalid damping, tolerance, or iteration limit",
            ));
        }
        let n = self.nodes.len();
        let mut meter = self.meter(n.saturating_mul(72))?;
        meter.visit(n)?;
        let total: f64 = self.seeds.values().sum();
        if !total.is_finite() {
            return Err(invalid("PPR seeds", "weight overflow"));
        }
        let restart: Vec<_> = self
            .nodes
            .iter()
            .map(|node| self.seeds.get(&node.id).map_or(0.0, |x| x / total))
            .collect();
        let mut mass = restart.clone();
        let mut next = vec![0.0; n];
        for _ in 0..options.max_iterations {
            meter.visit(n.saturating_add(self.edges.len().saturating_mul(2)))?;
            let dangling: f64 = self
                .adjacency
                .iter()
                .zip(&mass)
                .filter(|(row, _)| row.is_empty())
                .map(|(_, &p)| p)
                .sum();
            let teleport = 1.0 - options.damping + options.damping * dangling;
            for (out, p) in next.iter_mut().zip(&restart) {
                *out = teleport * p;
            }
            for (row, &p) in self.adjacency.iter().zip(&mass) {
                if row.is_empty() {
                    continue;
                }
                let transfer = options.damping * p / row.len() as f64;
                for &(peer, _) in row {
                    next[peer] += transfer;
                }
            }
            let residual: f64 = next.iter().zip(&mass).map(|(a, b)| (a - b).abs()).sum();
            std::mem::swap(&mut mass, &mut next);
            // Contraction certificate for L1 distance to the stationary distribution.
            if residual * options.damping <= options.tolerance * (1.0 - options.damping) {
                let mut scores: Vec<_> = self
                    .nodes
                    .iter()
                    .map(|node| node.id)
                    .zip(mass.iter().copied())
                    .collect();
                scores.sort_by(|(a, x), (b, y)| y.total_cmp(x).then_with(|| a.cmp(b)));
                meter.visit(0)?;
                return Ok(PprRanking {
                    _resident: meter.memory,
                    identity: self.identity.clone(),
                    mass,
                    scores,
                });
            }
        }
        Err(Error::ReasoningBudget {
            epoch: self.ctx.snapshot.commit,
            stratum: None,
            rule: None,
            resource: "PPR convergence iterations",
            used: options.max_iterations.saturating_add(1),
            limit: options.max_iterations,
        })
    }
}
