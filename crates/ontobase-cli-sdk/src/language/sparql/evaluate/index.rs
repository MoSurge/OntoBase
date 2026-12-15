//! Stable rank postings over the complete authorized time slice.
use super::*;
use crate::rdf::Triple;
use std::cmp::Ordering;
pub(super) struct Stored {
    pub(super) witnesses: Box<[super::super::super::Witness]>,
    pub(super) trust: TrustTier,
}
pub(crate) struct IndexedRdfGraph {
    pub(super) spo: Vec<(Triple, Stored)>,
    order: Vec<usize>,
    pos: Vec<usize>,
    osp: Vec<usize>,
    pso: Vec<usize>,
    pub(super) visits: usize,
    pub(super) bytes: usize,
}
impl IndexedRdfGraph {
    pub(super) fn new(map: BTreeMap<Triple, Proof>, visits: usize, bytes: usize) -> Self {
        let spo = map
            .into_iter()
            .map(|(k, p)| {
                (
                    k,
                    Stored {
                        witnesses: p.witnesses.into_iter().collect(),
                        trust: p.trust,
                    },
                )
            })
            .collect::<Vec<_>>();
        let order: Vec<_> = (0..spo.len()).collect();
        let mut pos = order.clone();
        let mut osp = order.clone();
        let mut pso = order.clone();
        pos.sort_unstable_by(|&a, &b| {
            let (x, y) = (&spo[a].0, &spo[b].0);
            x.predicate
                .cmp(&y.predicate)
                .then_with(|| x.object.cmp(&y.object))
                .then(a.cmp(&b))
        });
        osp.sort_unstable_by(|&a, &b| spo[a].0.object.cmp(&spo[b].0.object).then(a.cmp(&b)));
        pso.sort_unstable_by(|&a, &b| spo[a].0.predicate.cmp(&spo[b].0.predicate).then(a.cmp(&b)));
        Self {
            spo,
            order,
            pos,
            osp,
            pso,
            visits,
            bytes,
        }
    }
    pub(crate) fn weight(&self) -> usize {
        self.spo.iter().fold(2048usize, |n, (t, p)| {
            n.saturating_add(320)
                .saturating_add(term_size(&t.subject) + term_size(&t.object) + t.predicate.len())
                .saturating_add(
                    p.witnesses
                        .iter()
                        .map(|w| 64 + w.fact_id.capacity())
                        .sum::<usize>(),
                )
        })
    }
    pub(super) fn get(&self, t: &Triple) -> Option<&Stored> {
        self.spo
            .binary_search_by(|x| x.0.cmp(t))
            .ok()
            .map(|i| &self.spo[i].1)
    }
    // Every returned slice is already in SPO order, including predicate-only.
    pub(super) fn lookup(&self, s: Option<&Term>, p: Option<&str>, o: Option<&Term>) -> &[usize] {
        let range = |order: &[usize], cmp: &dyn Fn(&Triple) -> Ordering| {
            let lo = order.partition_point(|&i| cmp(&self.spo[i].0).is_lt());
            let hi = order.partition_point(|&i| !cmp(&self.spo[i].0).is_gt());
            lo..hi
        };
        match (s, p, o) {
            (Some(s), Some(p), o) => {
                &self.order[range(&self.order, &|t| {
                    t.subject
                        .cmp(s)
                        .then_with(|| t.predicate.as_str().cmp(p))
                        .then_with(|| o.map_or(Ordering::Equal, |o| t.object.cmp(o)))
                })]
            }
            (None, Some(p), Some(o)) => {
                &self.pos[range(&self.pos, &|t| {
                    t.predicate.as_str().cmp(p).then_with(|| t.object.cmp(o))
                })]
            }
            (s, None, Some(o)) => {
                &self.osp[range(&self.osp, &|t| {
                    t.object
                        .cmp(o)
                        .then_with(|| s.map_or(Ordering::Equal, |s| t.subject.cmp(s)))
                })]
            }
            (Some(s), None, None) => &self.order[range(&self.order, &|t| t.subject.cmp(s))],
            (None, Some(p), None) => &self.pso[range(&self.pso, &|t| t.predicate.as_str().cmp(p))],
            _ => &self.order,
        }
    }
    pub(super) fn scan(
        &self,
        ids: impl IntoIterator<Item = usize>,
        m: &mut Meter,
        mut f: impl FnMut(&Triple, &Stored, &mut Meter) -> Result<()>,
    ) -> Result<()> {
        let mut rank = 0;
        for i in ids {
            m.work(i + 1 - rank)?;
            rank = i + 1;
            let (t, p) = &self.spo[i];
            f(t, p, m)?;
        }
        if rank < self.spo.len() {
            m.work(self.spo.len() - rank)?;
        }
        Ok(())
    }
}
