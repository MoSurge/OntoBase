//! Weighted model counting of the union of authorized proof events. Event
//! ordinals are local to the pinned snapshot and shared across all proofs.
//! We compile a sentential decision diagram with a fixed right-linear vtree:
//! each decision has the exhaustive, disjoint primes !x and x on its left
//! leaf, and two subs on the remaining variables. Equal subs eliminate the
//! decision; the unique table shares identical decisions across the circuit.
use crate::{
    engine::{Budget, EngineError, Work},
    semiring::Dyadic,
};
use std::collections::{BTreeMap, BTreeSet};

type Id = usize;
const FALSE: Id = 0;
const TRUE: Id = 1;

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
struct Decision {
    event: usize,
    absent: Id,
    present: Id,
}

#[derive(Default)]
struct Diagram {
    nodes: Vec<(Decision, usize)>,
    unique: BTreeMap<Decision, Id>,
    unions: BTreeMap<(Id, Id), Id>,
}

/// OR has only one commutative cache entry for each unordered pair.
fn pair(a: Id, b: Id) -> (Id, Id) {
    (a.min(b), a.max(b))
}

enum Task {
    Expand((Id, Id), usize),
    Finish {
        inputs: (Id, Id),
        event: usize,
        absent: (Id, Id),
        present: (Id, Id),
    },
}

impl Diagram {
    fn decision(&self, id: Id) -> Decision {
        self.nodes[id - 2].0
    }
    fn height(&self, id: Id) -> usize {
        if id < 2 { 0 } else { self.nodes[id - 2].1 }
    }
    fn make(&mut self, node: Decision, work: &mut Work<'_>) -> Result<Id, EngineError> {
        if node.absent == node.present {
            return Ok(node.absent);
        }
        if let Some(&id) = self.unique.get(&node) {
            return Ok(id);
        }
        let height = 1 + self.height(node.absent).max(self.height(node.present));
        work.depth(height)?;
        work.derive()?;
        work.allocate(128)?;
        let id = self.nodes.len() + 2;
        self.nodes.push((node, height));
        self.unique.insert(node, id);
        Ok(id)
    }
    fn known(&self, inputs: (Id, Id)) -> Option<Id> {
        let (a, b) = inputs;
        if a == TRUE || b == TRUE {
            Some(TRUE)
        } else if a == FALSE || a == b {
            Some(b)
        } else {
            self.unions.get(&inputs).copied()
        }
    }
    fn cofactors(&self, id: Id, event: usize) -> (Id, Id) {
        let node = self.decision(id);
        if node.event == event {
            (node.absent, node.present)
        } else {
            (id, id)
        }
    }
    fn union(&mut self, a: Id, b: Id, work: &mut Work<'_>) -> Result<Id, EngineError> {
        let inputs = pair(a, b);
        if let Some(id) = self.known(inputs) {
            return Ok(id);
        }
        let mut stack = vec![Task::Expand(inputs, 0)];
        while let Some(task) = stack.pop() {
            work.visit(1)?;
            match task {
                Task::Expand((lo, hi), depth) => {
                    if self.known((lo, hi)).is_some() {
                        continue;
                    }
                    work.depth(depth + 1)?;
                    let event = self.decision(lo).event.min(self.decision(hi).event);
                    let (a0, a1) = self.cofactors(lo, event);
                    let (b0, b1) = self.cofactors(hi, event);
                    let absent = pair(a0, b0);
                    let present = pair(a1, b1);
                    work.allocate(3 * size_of::<Task>())?;
                    stack.push(Task::Finish {
                        inputs: (lo, hi),
                        event,
                        absent,
                        present,
                    });
                    stack.push(Task::Expand(present, depth + 1));
                    stack.push(Task::Expand(absent, depth + 1));
                }
                Task::Finish {
                    inputs,
                    event,
                    absent,
                    present,
                } => {
                    let lookup = |key| {
                        self.known(key)
                            .ok_or(EngineError::Invalid("unresolved SDD sub"))
                    };
                    let node = Decision {
                        event,
                        absent: lookup(absent)?,
                        present: lookup(present)?,
                    };
                    let id = self.make(node, work)?;
                    work.allocate(96)?;
                    self.unions.insert(inputs, id);
                }
            }
        }
        self.known(inputs)
            .ok_or(EngineError::Invalid("unresolved SDD root"))
    }

    /// Node IDs are topological: both subs exist before a node is interned.
    /// Score only the reachable reduced circuit, not discarded proof branches.
    fn evaluate(
        &self,
        root: Id,
        weights: &[Dyadic],
        work: &mut Work<'_>,
    ) -> Result<Dyadic, EngineError> {
        if root < 2 {
            return Ok(if root == TRUE {
                Dyadic::one()
            } else {
                Dyadic::zero()
            });
        }
        let mut stack = vec![root];
        let mut reachable = BTreeSet::new();
        while let Some(id) = stack.pop() {
            work.visit(1)?;
            if id < 2 || !reachable.insert(id) {
                continue;
            }
            work.allocate(96)?;
            let n = self.decision(id);
            stack.extend([n.absent, n.present]);
        }
        let mut values = BTreeMap::from([(FALSE, Dyadic::zero()), (TRUE, Dyadic::one())]);
        for id in reachable {
            work.visit(1)?;
            let n = self.decision(id);
            let p = &weights[n.event];
            let low = &values[&n.absent];
            let high = &values[&n.present];
            // Complements may have a wide numerator even for a tiny one-word
            // probability. Charge multiply/add scratch and limb work before
            // exact arithmetic, including aligned addition at the larger scale.
            let cw = (p.fractional_bits() + 1).div_ceil(32);
            let pw = p.numerator_words().len();
            let lw = low.numerator_words().len();
            let hw = high.numerator_words().len();
            let sum_words =
                (2 + p.fractional_bits() + low.fractional_bits().max(high.fractional_bits()))
                    .div_ceil(32);
            let scratch_words = cw + (cw + lw) + (pw + hw) + sum_words;
            work.visit(cw * lw + pw * hw + scratch_words)?;
            work.allocate(2 * size_of::<u32>() * scratch_words)?;
            let absent = p.complement()?.checked_mul(low)?;
            let present = p.checked_mul(high)?;
            let answer = absent.checked_add(&present)?;
            work.allocate(96 + answer.numerator_words().len() * size_of::<u32>())?;
            values.insert(id, answer);
        }
        work.visit(0)?;
        values
            .remove(&root)
            .ok_or(EngineError::Invalid("unscored SDD root"))
    }
}

/// Count a positive DNF exactly under the independent Stated event model.
/// A repeated index in a conjunction denotes the same event. Proof ranking
/// and the decision whether this DNF covers the full lineage are caller-owned.
pub(crate) fn probability(
    proofs: &[Vec<usize>],
    weights: &[Dyadic],
    budget: &Budget,
) -> Result<Dyadic, EngineError> {
    let mut work = Work::new(budget);
    work.visit(1)?;
    let mut diagram = Diagram::default();
    let mut root = FALSE;
    for proof in proofs {
        let sort_levels = proof.len().checked_ilog2().unwrap_or(0) as usize;
        work.visit(1usize.saturating_add(proof.len().saturating_mul(1 + sort_levels)))?;
        work.allocate(proof.len().saturating_mul(size_of::<usize>()))?;
        let mut events = proof.clone();
        events.sort_unstable();
        events.dedup();
        work.depth(events.len())?;
        let mut clause = TRUE;
        for event in events.into_iter().rev() {
            if weights.get(event).is_none_or(|p| p > &Dyadic::one()) {
                return Err(EngineError::Invalid(
                    "unknown Stated event or non-probability weight",
                ));
            }
            clause = diagram.make(
                Decision {
                    event,
                    absent: FALSE,
                    present: clause,
                },
                &mut work,
            )?;
        }
        root = diagram.union(root, clause, &mut work)?;
    }
    diagram.evaluate(root, weights, &mut work)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_events_are_counted_once_even_when_proofs_repeat() {
        let weights = vec![Dyadic::from_parts(1, 1).unwrap(); 3];
        let budget = Budget::default();
        let full = vec![vec![0, 1], vec![0, 2]];
        assert_eq!(
            probability(&full, &weights, &budget).unwrap(),
            Dyadic::from_parts(3, 3).unwrap()
        );
        assert_eq!(
            probability(&full[..1], &weights, &budget).unwrap(),
            Dyadic::from_parts(1, 2).unwrap()
        );
        let duplicates = vec![vec![2, 0, 2], vec![0, 1], vec![1, 0], vec![0, 1, 2]];
        assert_eq!(
            probability(&duplicates, &weights, &budget).unwrap(),
            Dyadic::from_parts(3, 3).unwrap()
        );
        assert_eq!(probability(&[], &[], &budget).unwrap(), Dyadic::zero());
        assert_eq!(probability(&[vec![]], &[], &budget).unwrap(), Dyadic::one());
        assert!(
            probability(
                &full,
                &weights,
                &Budget {
                    max_bytes: 1,
                    ..budget
                }
            )
            .is_err()
        );
        assert!(probability(&[vec![0]], &[Dyadic::from_u64(2)], &budget).is_err());
    }

    #[test]
    fn depth_budget_applies_to_the_compiled_diagram_and_128_factors_stay_exact() {
        // OR-ing one-event clauses in reverse variable order is shallow per
        // apply call but grows a chain in the actual diagram.
        let clauses = (0..4).rev().map(|event| vec![event]).collect::<Vec<_>>();
        let half = Dyadic::from_parts(1, 1).unwrap();
        assert!(matches!(
            probability(
                &clauses,
                &vec![half; 4],
                &Budget {
                    max_depth: 2,
                    ..Budget::default()
                }
            ),
            Err(EngineError::Budget {
                resource: "depth",
                ..
            })
        ));
        let tiny = Dyadic::from_parts(1, 24).unwrap();
        let weights = vec![tiny; 128];
        let proof = (0..128).collect();
        assert_eq!(
            probability(&[proof], &weights, &Budget::default()).unwrap(),
            Dyadic::from_parts(1, 3072).unwrap()
        );
    }

    #[test]
    fn compiled_lineage_agrees_with_enumeration_for_every_boolean_world() {
        // Five independent Bernoulli events. The oracle uses integer mass on
        // 32 complete worlds with denominator 4^5; it does not call Dyadic
        // operations or inspect the decision diagram during enumeration.
        let quarters = [0u64, 1, 2, 3, 4];
        let weights = quarters.map(|q| Dyadic::from_parts(q, 2).unwrap());
        let mut state = 19u64;
        for n in 0..256 {
            let proofs = (0..n % 10)
                .map(|_| {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                    (0..5)
                        .filter(|b| ((state >> 32) & (1 << b)) != 0)
                        .collect::<Vec<usize>>()
                })
                .collect::<Vec<_>>();
            let mut mass = 0u64;
            for world in 0..32 {
                if proofs
                    .iter()
                    .any(|c| c.iter().all(|&bit| world & (1 << bit) != 0))
                {
                    mass += (0..5)
                        .map(|i| {
                            if world & (1 << i) != 0 {
                                quarters[i]
                            } else {
                                4 - quarters[i]
                            }
                        })
                        .product::<u64>();
                }
            }
            assert_eq!(
                probability(&proofs, &weights, &Budget::default()).unwrap(),
                Dyadic::from_parts(mass, 10).unwrap()
            );
        }
    }
}
