//! Authorize a batch of inferred field witnesses at one pinned business instant.
use super::*;
use crate::join::JoinReservation;
use datafusion_execution::memory_pool::MemoryPool;
use std::collections::{BTreeMap, BTreeSet};

type Witness = (FactId, ReasoningTriple);
type Roots = BTreeMap<Witness, Vec<FactHandle>>;

impl QuerySession {
    /// Resolve the exact IDs of already authorized field rows. A different
    /// assertion about the same triple cannot certify a field's payload.
    pub async fn media_proofs(
        &self,
        requested: &BTreeSet<Witness>,
        max_visits: usize,
    ) -> Result<Roots> {
        if requested.is_empty() {
            return Ok(BTreeMap::new());
        }
        let ctx = self.context();
        let at = ctx.snapshot.valid_at.ok_or(Error::PermissionDenied)?;
        let read = &self.reader;
        let budget = ReasoningBudget {
            max_candidates: max_visits.min(read.budget.max_candidates),
            ..read.budget
        };
        let tenant = ctx.snapshot.branch.tenant;
        let options = JoinOptions {
            max_visits: budget.max_candidates,
            max_bytes: budget.max_bytes,
            timeout: budget.timeout,
            ..Default::default()
        };
        let pool: Arc<dyn MemoryPool> = Arc::new(FairSpillPool::new(options.max_bytes));
        let limits = JoinContext::new(options, &pool).map_err(|source| Error::Backend {
            operation: "grounding proof budget",
            source: Box::new(source),
        })?;
        let mut retained = limits.reserve(0)?;
        let mut result = Roots::new();
        for &(id, goal) in requested {
            limits.visit(1)?;
            let left = ReasoningBudget {
                max_candidates: limits.remaining_visits(),
                max_bytes: limits.remaining_bytes(),
                timeout: limits.remaining_time(),
                ..budget
            };
            let (tree, visits) = tokio::time::timeout(
                left.timeout,
                read.view.retrieval_proof(ctx, id, &*read.graph, left),
            )
            .await
            .map_err(|_| Error::Timeout {
                operation: "grounding proofs",
                timeout: budget.timeout,
            })??;
            limits.visit(visits)?;
            let Some(tree) = tree else {
                continue;
            };
            if tree.conclusion != goal || !tree.valid.contains(at) {
                continue;
            }
            let mut leaves = BTreeMap::new();
            let mut walk = LeafWalk {
                tenant,
                at,
                limits: &limits,
                retained: &mut retained,
                leaves: &mut leaves,
            };
            walk.visit(&tree, budget.max_depth.min(128))?;
            if !leaves.is_empty() {
                retained.grow(2 * size_of::<(Witness, Vec<FactHandle>)>())?;
                result.insert((id, goal), leaves.into_values().collect());
            }
        }
        limits.check()?;
        Ok(result)
    }
}

struct LeafWalk<'a> {
    tenant: TenantId,
    at: TimestampNs,
    limits: &'a JoinContext,
    retained: &'a mut JoinReservation,
    leaves: &'a mut BTreeMap<FactId, FactHandle>,
}
impl LeafWalk<'_> {
    fn visit(&mut self, tree: &ProofNode, depth_left: usize) -> Result<()> {
        self.limits.visit(1)?;
        if !tree.valid.contains(self.at) {
            return Err(Error::PermissionDenied);
        }
        for premise in &tree.premises {
            match premise {
                Evidence::Stated(row)
                    if row.handle.kind == FactKind::Stated
                        && row.handle.tenant == self.tenant
                        && row.valid.contains(self.at) =>
                {
                    self.limits.visit(1)?;
                    if let std::collections::btree_map::Entry::Vacant(slot) =
                        self.leaves.entry(row.handle.id)
                    {
                        self.retained.grow(3 * size_of::<FactHandle>())?;
                        slot.insert(row.handle.clone());
                    }
                }
                Evidence::Inferred(child) if depth_left > 0 => self.visit(child, depth_left - 1)?,
                _ => return Err(Error::PermissionDenied),
            }
        }
        Ok(())
    }
}
