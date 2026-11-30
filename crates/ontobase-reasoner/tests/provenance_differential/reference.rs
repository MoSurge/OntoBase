//! From scratch, enumerate all rooted vertex-simple paths of the source
//! multigraph. No production rule join, SCC, proof or score operator is used.
use super::corpus::*;
use ontobase_reasoner::{
    engine::PolicyFactor,
    explain::{PolicyAtom, PolicyMonomial},
    semiring::{Dyadic, Scores},
};
use ontobase_traits::{FactId, TrustTier};
use std::collections::{BTreeMap, BTreeSet};

// One root, one optional rule factor, up to three traversed edges, plus
// one direct incoming edge in the bag check. All arithmetic is exact in u32.
const SCALE: u32 = 1 << 18;
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Weight {
    product: u32,
    bottleneck: u8,
    cost: u8,
}
impl Weight {
    fn one() -> Self {
        Self {
            product: SCALE,
            bottleneck: 8,
            cost: 0,
        }
    }
    fn extend(self, q: u8) -> Self {
        let prod = self.product * u32::from(q);
        assert_eq!(prod % 8, 0);
        Self {
            product: prod / 8,
            bottleneck: self.bottleneck.min(q),
            cost: self.cost + 8 - q,
        }
    }
    fn root(family: Family, node: usize, kind: u32, q: u8) -> Self {
        let mut value = Self::one().extend(q);
        if matches!(family, Family::MutualOwnership) && node % 2 == 1 && kind == 0 {
            value.product = value.product * 5 / 8;
            value.bottleneck = value.bottleneck.min(5);
            value.cost += 16; // rule cost exactly 2, units are eighths.
        }
        value
    }
    fn union(self, b: Self) -> Self {
        Self {
            product: self.product.max(b.product),
            bottleneck: self.bottleneck.max(b.bottleneck),
            cost: self.cost.min(b.cost),
        }
    }
    pub fn scores(self) -> Scores {
        Scores {
            viterbi: Dyadic::from_parts(self.product.into(), 18).unwrap(),
            godel: Dyadic::from_parts(self.bottleneck.into(), 3).unwrap(),
            tropical: Dyadic::from_parts(self.cost.into(), 3).unwrap(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Path {
    pub leaf_bits: u32,
    pub policy: u8,
    pub weight: Weight,
}

pub fn solve(family: Family, slots: &[Slot], at: i64) -> [Vec<Path>; NODES] {
    let mut paths = std::array::from_fn(|_| Vec::new());
    let mut todo = Vec::new();
    for (i, slot) in slots.iter().enumerate() {
        if let Source::Root { node, kind } = slot.source
            && let Some(v) = slot.at(at)
        {
            todo.push((
                node,
                1u8 << node,
                Path {
                    leaf_bits: 1 << i,
                    policy: v.policy,
                    weight: Weight::root(family, node, kind, v.q),
                },
            ));
        }
    }
    while let Some((node, visited, p)) = todo.pop() {
        for (i, slot) in slots.iter().enumerate() {
            if let Source::Edge { from, to } = slot.source
                && from == node
                && visited & (1 << to) == 0
                && let Some(v) = slot.at(at)
            {
                todo.push((
                    to,
                    visited | 1 << to,
                    Path {
                        leaf_bits: p.leaf_bits | 1 << i,
                        policy: p.policy | v.policy,
                        weight: p.weight.extend(v.q),
                    },
                ));
            }
        }
        paths[node].push(p);
    }
    paths
}
pub fn best<'a>(paths: impl Iterator<Item = &'a Path>) -> Option<Weight> {
    paths.map(|p| p.weight).reduce(Weight::union)
}
pub fn leaves(bits: u32) -> Vec<FactId> {
    (0..32).filter(|i| bits & (1 << i) != 0).map(id).collect()
}
pub fn trust(bits: u32) -> TrustTier {
    if (0..32).any(|i| bits & (1 << i) != 0 && i % 3 == 1) {
        TrustTier::ExternalUntrusted
    } else {
        TrustTier::UserDirect
    }
}

pub fn monomial(mask: u8) -> PolicyMonomial {
    let mut poly = PolicyMonomial::from([PolicyAtom::Namespace("analysis".into())]);
    for tag in tags(mask).iter() {
        poly.insert(PolicyAtom::Tag {
            namespace: "analysis".into(),
            tag: tag.clone(),
        });
    }
    poly
}
pub fn monomials<'a>(
    paths: impl Iterator<Item = &'a Path>,
) -> (BTreeMap<PolicyMonomial, u64>, BTreeSet<PolicyMonomial>) {
    let mut counts = BTreeMap::new();
    for p in paths {
        *counts.entry(monomial(p.policy)).or_default() += 1;
    }
    let minimal = counts
        .keys()
        .filter(|m| !counts.keys().any(|n| n != *m && n.is_subset(m)))
        .cloned()
        .collect();
    (counts, minimal)
}

#[derive(Default)]
pub struct Direct {
    pub scores: BTreeMap<Scores, u64>,
    pub policies: BTreeMap<Vec<PolicyFactor>, u64>,
}
pub fn direct_supports(
    family: Family,
    slots: &[Slot],
    at: i64,
    paths: &[Vec<Path>; NODES],
) -> [Direct; NODES] {
    let mut bags: [Direct; NODES] = std::array::from_fn(|_| Direct::default());
    let ground: [Option<Weight>; NODES] = std::array::from_fn(|i| best(paths[i].iter()));
    for slot in slots {
        let Some(v) = slot.at(at) else { continue };
        let mut factors = vec![PolicyFactor::Leaf {
            namespace: "analysis".into(),
            tags: tags(v.policy),
        }];
        let (to, weight) = match slot.source {
            Source::Root { node, kind } => (node, Weight::root(family, node, kind, v.q)),
            Source::Edge { from, to } => {
                let Some(prefix) = ground[from] else { continue };
                factors.push(PolicyFactor::Inferred(family.head(from)));
                (to, prefix.extend(v.q))
            }
        };
        factors.sort();
        *bags[to].policies.entry(factors).or_default() += 1;
        *bags[to].scores.entry(weight.scores()).or_default() += 1;
    }
    bags
}
