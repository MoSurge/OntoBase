use std::collections::{BTreeMap, BTreeSet};

use crate::{ModelError, Result};

/// Limits apply to each index build. Work units cover visited vertices, arcs
/// and allocated hub labels, including those examined by repeated hub walks.
#[derive(Clone, Copy, Debug)]
pub struct HierarchyBudget {
    pub max_nodes: usize,
    pub max_edges: usize,
    pub max_work: usize,
}

impl Default for HierarchyBudget {
    fn default() -> Self {
        Self {
            max_nodes: 100_000,
            max_edges: 1_000_000,
            max_work: 8_000_000,
        }
    }
}

/// Maps source IDs to equivalence components. Intervals index tree ancestry;
/// the two sorted hub lists cover paths that leave the spanning forest.
#[derive(Debug)]
pub struct Hierarchy<T> {
    component: BTreeMap<T, usize>,
    intervals: Vec<(usize, usize)>,
    to_hub: Vec<Vec<usize>>,
    from_hub: Vec<Vec<usize>>,
}

impl<T: Copy + Ord> Hierarchy<T> {
    pub fn build(
        nodes: impl IntoIterator<Item = T>,
        subtypes: &[(T, T)],
        equivalents: &[(T, T)],
        budget: HierarchyBudget,
    ) -> Result<Self> {
        let mut indices = BTreeMap::new();
        for node in nodes {
            let next = indices.len();
            indices.entry(node).or_insert(next);
            if indices.len() > budget.max_nodes {
                return Err(ModelError::Budget("hierarchy nodes"));
            }
        }
        let edges = equivalents
            .len()
            .saturating_mul(2)
            .saturating_add(subtypes.len());
        if edges > budget.max_edges {
            return Err(ModelError::Budget("hierarchy edges"));
        }
        let mut work = budget.max_work;
        charge(&mut work, indices.len().saturating_add(edges))?;
        let mut forward = vec![Vec::new(); indices.len()];
        let mut reverse = forward.clone();
        let mut arc = |from: T, to: T| -> Result<()> {
            let from = *indices
                .get(&from)
                .ok_or_else(|| ModelError::invalid("undeclared hierarchy endpoint"))?;
            let to = *indices
                .get(&to)
                .ok_or_else(|| ModelError::invalid("undeclared hierarchy endpoint"))?;
            forward[from].push(to);
            reverse[to].push(from);
            Ok(())
        };
        for &(child, parent) in subtypes {
            arc(child, parent)?;
        }
        for &(a, b) in equivalents {
            arc(a, b)?;
            arc(b, a)?;
        }

        let (components, n) = scc(&forward, &reverse, &mut work)?;
        let mut dag = vec![BTreeSet::new(); n];
        for (source, links) in forward.iter().enumerate() {
            let source = components[source];
            for &dest in links {
                let dest = components[dest];
                if source != dest {
                    dag[source].insert(dest);
                }
            }
        }
        // One parent per component forms a forest; all other arcs are cross-arcs.
        let dag: Vec<Vec<_>> = dag
            .into_iter()
            .map(|links| links.into_iter().collect())
            .collect();
        let mut down = vec![Vec::new(); n];
        let mut tree = vec![Vec::new(); n];
        let mut roots = Vec::new();
        let mut hubs = BTreeSet::new();
        for (child, parents) in dag.iter().enumerate() {
            for &p in parents {
                down[p].push(child);
            }
            if let Some((&p, others)) = parents.split_first() {
                tree[p].push(child);
                hubs.extend(others.iter().copied());
            } else {
                roots.push(child);
            }
        }
        let intervals = intervals(&tree, &roots);
        let mut to_hub = vec![Vec::new(); n];
        let mut from_hub = vec![Vec::new(); n];
        let mut visited = vec![usize::MAX; n];
        let mut reverse_visited = visited.clone();
        for hub in hubs {
            label(hub, &down, &mut visited, &mut to_hub, &mut work)?;
            label(hub, &dag, &mut reverse_visited, &mut from_hub, &mut work)?;
        }
        let component = indices
            .into_iter()
            .map(|(id, index)| (id, components[index]))
            .collect();
        Ok(Self {
            component,
            intervals,
            to_hub,
            from_hub,
        })
    }

    pub fn is_subtype(&self, child: T, parent: T) -> bool {
        let (Some(&a), Some(&b)) = (self.component.get(&child), self.component.get(&parent)) else {
            return false;
        };
        let (pre, post) = self.intervals[b];
        let point = self.intervals[a].0;
        if pre <= point && point < post {
            return true;
        }
        let (mut left, mut right) = (self.to_hub[a].as_slice(), self.from_hub[b].as_slice());
        while let (Some((x, xs)), Some((y, ys))) = (left.split_first(), right.split_first()) {
            match x.cmp(y) {
                std::cmp::Ordering::Less => left = xs,
                std::cmp::Ordering::Greater => right = ys,
                std::cmp::Ordering::Equal => return true,
            }
        }
        false
    }

    pub fn equivalent(&self, a: T, b: T) -> bool {
        self.component
            .get(&a)
            .is_some_and(|x| Some(x) == self.component.get(&b))
    }
}

fn charge(remaining: &mut usize, units: usize) -> Result<()> {
    *remaining = remaining
        .checked_sub(units)
        .ok_or(ModelError::Budget("hierarchy work"))?;
    Ok(())
}

/// Iterative Kosaraju keeps long but valid chains off the process stack.
fn scc(
    out: &[Vec<usize>],
    incoming: &[Vec<usize>],
    work: &mut usize,
) -> Result<(Vec<usize>, usize)> {
    let mut seen = vec![false; out.len()];
    let mut order = Vec::with_capacity(out.len());
    for start in 0..out.len() {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        let mut stack = vec![(start, 0)];
        while let Some((node, next)) = stack.last_mut() {
            if let Some(&to) = out[*node].get(*next) {
                *next += 1;
                charge(work, 1)?;
                if !seen[to] {
                    seen[to] = true;
                    stack.push((to, 0));
                }
            } else {
                order.push(*node);
                stack.pop();
            }
        }
    }
    let mut component = vec![usize::MAX; out.len()];
    let mut count = 0;
    for start in order.into_iter().rev() {
        if component[start] != usize::MAX {
            continue;
        }
        component[start] = count;
        let mut stack = vec![start];
        while let Some(node) = stack.pop() {
            charge(work, 1 + incoming[node].len())?;
            for &to in &incoming[node] {
                if component[to] == usize::MAX {
                    component[to] = count;
                    stack.push(to);
                }
            }
        }
        count += 1;
    }
    Ok((component, count))
}

fn intervals(tree: &[Vec<usize>], roots: &[usize]) -> Vec<(usize, usize)> {
    let mut result = vec![(0, 0); tree.len()];
    let mut next = 0;
    for &root in roots {
        let mut stack = vec![(root, false)];
        while let Some((node, exit)) = stack.pop() {
            if exit {
                result[node].1 = next;
            } else {
                result[node].0 = next;
                next += 1;
                stack.push((node, true));
                stack.extend(tree[node].iter().rev().map(|&child| (child, false)));
            }
        }
    }
    result
}

fn label(
    hub: usize,
    edges: &[Vec<usize>],
    seen: &mut [usize],
    labels: &mut [Vec<usize>],
    work: &mut usize,
) -> Result<()> {
    let mut stack = vec![hub];
    seen[hub] = hub;
    while let Some(node) = stack.pop() {
        charge(work, 1 + edges[node].len())?;
        labels[node].push(hub);
        for &to in &edges[node] {
            if seen[to] != hub {
                seen[to] = hub;
                stack.push(to);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scc_intervals_and_cross_labels_match_transitive_closure() {
        let mut seed = 17u64;
        for round in 0..48 {
            let n = 19;
            let mut edges = vec![(0, 1), (0, 2), (1, 3), (2, 3), (4, 5), (5, 4)];
            for _ in 0..round {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                edges.push(((seed as usize >> 3) % n, ((seed >> 32) as usize) % n));
            }
            let index =
                Hierarchy::build(0..n, &edges, &[(6, 7)], HierarchyBudget::default()).unwrap();
            edges.extend([(6, 7), (7, 6)]);
            for a in 0..n {
                let mut reachable = BTreeSet::from([a]);
                let mut stack = vec![a];
                while let Some(node) = stack.pop() {
                    for &(_, to) in edges.iter().filter(|p| p.0 == node) {
                        if reachable.insert(to) {
                            stack.push(to);
                        }
                    }
                }
                for b in 0..n {
                    assert_eq!(index.is_subtype(a, b), reachable.contains(&b));
                }
            }
            assert!(index.equivalent(4, 5));
            assert!(index.equivalent(6, 7));
        }
    }

    #[test]
    fn limits_and_unknown_endpoints_fail_closed() {
        assert!(Hierarchy::build([1], &[(1, 2)], &[], HierarchyBudget::default()).is_err());
        let b = HierarchyBudget {
            max_work: 2,
            ..Default::default()
        };
        assert!(matches!(
            Hierarchy::build(0..5, &[(0, 1)], &[], b),
            Err(ModelError::Budget(_))
        ));
    }
}
