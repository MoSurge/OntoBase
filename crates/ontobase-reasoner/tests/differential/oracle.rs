//! Independent from the production evaluator. At each time boundary discard
//! all prior reachability and solve the raw Stated adjacency from scratch.
use super::corpus::*;
use ontobase_reasoner::{engine::Span, program::Triple};
use std::collections::BTreeSet;

pub type Projection = BTreeSet<(Triple, Span)>;

pub fn recompute(family: Family, nodes: u8, rows: &Rows) -> Projection {
    let count = usize::from(nodes);
    let mut cover = vec![0u8; count * count];
    for at in 0..TIMES.len() {
        let mut links = vec![0u32; count];
        let mut roots = vec![0u32; count];
        for (&Slot(s, p, o, start), &end) in rows {
            if usize::from(start) <= at && end.is_none_or(|end| at < usize::from(end)) {
                let out = if p == LINK { &mut links } else { &mut roots };
                out[usize::from(s)] |= 1 << o;
            }
        }
        // Warshall computes non-empty directed paths, including reflexive
        // answers only when a non-empty cycle justifies them.
        for via in 0..count {
            let destinations = links[via];
            for out in &mut links {
                if *out & (1 << via) != 0 {
                    *out |= destinations;
                }
            }
        }
        for s in 0..count {
            let mut targets = links[s];
            if family == Family::Ownership {
                // Control requires an external root (the investment). A set of
                // reciprocal holdings alone never constitutes such a root.
                targets = roots[s];
                for (o, &descendants) in links.iter().enumerate() {
                    if roots[s] & (1 << o) != 0 {
                        targets |= descendants;
                    }
                }
            }
            while targets != 0 {
                let o = targets.trailing_zeros() as usize;
                cover[s * count + o] |= 1 << at;
                targets &= targets - 1;
            }
        }
    }
    let mut result = Projection::new();
    for (pair, mask) in cover.into_iter().enumerate().filter(|(_, mask)| *mask != 0) {
        let mut start = None;
        for (i, end) in TIMES.iter().copied().map(Some).chain([None]).enumerate() {
            if mask & (1 << i) != 0 {
                if start.is_none() {
                    start = end;
                }
            } else if let Some(lo) = start.take() {
                for p in [REACH, ALERT] {
                    result.insert((
                        triple((pair / count) as u8, p, (pair % count) as u8),
                        Span { start: lo, end },
                    ));
                }
            }
        }
    }
    result
}
