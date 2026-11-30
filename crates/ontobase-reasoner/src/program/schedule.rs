use super::{Fuel, ProgramError, Rule, Stratum};
use ontobase_traits::PredId;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn schedule(
    rules: &[Rule],
    subscriptions: &BTreeMap<PredId, Vec<(usize, usize)>>,
    max_edges: usize,
    fuel: &mut Fuel,
) -> Result<Vec<Stratum>, ProgramError> {
    // All rules defining a predicate contribute to its least fixed point.
    let mut heads: BTreeMap<PredId, Vec<usize>> = BTreeMap::new();
    for (index, rule) in rules.iter().enumerate() {
        heads.entry(rule.head.predicate).or_default().push(index);
    }
    let ordinal: BTreeMap<_, _> = heads
        .keys()
        .copied()
        .enumerate()
        .map(|(i, k)| (k, i))
        .collect();
    let mut adjacency = Vec::with_capacity(heads.len());
    let mut edge_count: usize = 0;
    for head in heads.keys() {
        let mut targets = BTreeSet::new();
        for &(listener, _) in subscriptions.get(head).into_iter().flatten() {
            fuel.charge(1)?;
            let index = ordinal[&rules[listener].head.predicate];
            if targets.insert(index) {
                edge_count += 1;
                if edge_count > max_edges {
                    return Err(ProgramError::Budget("rule dependencies"));
                }
            }
        }
        adjacency.push(targets.into_iter().collect::<Vec<_>>());
    }
    let by_head: Vec<_> = heads.into_values().collect();
    let mut result = Vec::new();
    for component in tarjan(&adjacency, fuel)?.into_iter().rev() {
        let recursive =
            component.len() > 1 || adjacency[component[0]].binary_search(&component[0]).is_ok();
        let mut indices = Vec::new();
        for p in component {
            indices.extend_from_slice(&by_head[p]);
        }
        indices.sort_unstable();
        result.push(Stratum {
            recursive,
            rules: indices,
        });
    }
    Ok(result)
}

/// Iterative Tarjan. The membership stack spans DFS frames and retains a
/// vertex until its component root closes. Components close sink-first.
fn tarjan(out: &[Vec<usize>], fuel: &mut Fuel) -> Result<Vec<Vec<usize>>, ProgramError> {
    let mut stamp = 0;
    let mut index = vec![usize::MAX; out.len()];
    let mut low = vec![0; out.len()];
    let mut active = vec![false; out.len()];
    let mut members = Vec::new();
    let mut dfs = Vec::new();
    let mut components = Vec::new();
    for root in 0..out.len() {
        if index[root] != usize::MAX {
            continue;
        }
        index[root] = stamp;
        low[root] = stamp;
        stamp += 1;
        active[root] = true;
        members.push(root);
        dfs.push((root, 0));
        while let Some(&mut (v, ref mut edge)) = dfs.last_mut() {
            fuel.charge(1)?;
            if let Some(&w) = out[v].get(*edge) {
                *edge += 1;
                if index[w] == usize::MAX {
                    index[w] = stamp;
                    low[w] = stamp;
                    stamp += 1;
                    active[w] = true;
                    members.push(w);
                    dfs.push((w, 0));
                } else if active[w] {
                    low[v] = low[v].min(index[w]);
                }
            } else {
                dfs.pop();
                if let Some(&(parent, _)) = dfs.last() {
                    low[parent] = low[parent].min(low[v]);
                }
                if low[v] == index[v] {
                    let mut component = Vec::new();
                    while let Some(w) = members.pop() {
                        active[w] = false;
                        component.push(w);
                        if w == v {
                            break;
                        }
                    }
                    components.push(component);
                }
            }
        }
    }
    Ok(components)
}
