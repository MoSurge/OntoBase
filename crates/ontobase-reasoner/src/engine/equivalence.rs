//! Temporal identity components over the original, individually authorized assertions.
use super::{Budget, Engine, EngineError, Source, Work};
use crate::program::object_node;
pub use ontobase_traits::AliasFact;
use ontobase_traits::{
    FactChange, FactHandle, FactRecord, NodeId, PredId, TimestampNs, ValidInterval,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};
#[cfg(test)]
mod tests;

const SMALL: usize = 8;
type Row = Arc<FactRecord>;
type Edge = (NodeId, Row);

#[derive(Clone, Default)]
pub(super) struct EquivalenceIndex {
    predicate: Option<PredId>,
    edges: BTreeMap<Source, Row>,
    slices: BTreeMap<i64, Arc<Components>>,
}

#[derive(Clone, Default)]
struct Components {
    links: BTreeMap<NodeId, Vec<Edge>>,
    canonical: BTreeMap<NodeId, NodeId>,
    clusters: BTreeMap<NodeId, Cluster>,
}

#[derive(Clone)]
enum Cluster {
    Small(Vec<NodeId>),
    Fused(BTreeMap<Source, Row>),
}

impl EquivalenceIndex {
    pub(super) fn update(
        &mut self,
        predicate: PredId,
        rows: &BTreeMap<Source, Row>,
        changes: &[FactChange],
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        self.predicate = Some(predicate);
        let topology_changed = changes.iter().any(|c| c.fact.predicate == predicate);
        for c in changes {
            work.visit(1)?;
            let source = Source::from(&c.fact);
            let row = rows.get(&source);
            if c.fact.predicate == predicate {
                if let Some(row) = row {
                    if object_node(row.object).is_none() {
                        return Err(EngineError::Invalid("sameAs requires node endpoints"));
                    }
                    work.allocate(96)?;
                    self.edges.insert(source, row.clone());
                } else {
                    self.edges.remove(&source);
                }
            } else if !topology_changed {
                // No fan-out on small components. Ordinary member updates
                // change only that source's slot in a canonical projection.
                for s in self.slices.values_mut() {
                    work.visit(1)?;
                    let Some(&rep) = s.canonical.get(&c.fact.subject) else {
                        continue;
                    };
                    if matches!(s.clusters.get(&rep), Some(Cluster::Fused(_))) {
                        let Some(Cluster::Fused(fused)) = Arc::make_mut(s).clusters.get_mut(&rep)
                        else {
                            continue;
                        };
                        if let Some(r) = row {
                            work.allocate(80)?;
                            fused.insert(source, r.clone());
                        } else {
                            fused.remove(&source);
                        }
                    }
                }
            }
        }
        if !topology_changed {
            return Ok(());
        }
        let mut events: BTreeMap<i64, Vec<(Source, bool)>> = BTreeMap::new();
        for (&source, row) in &self.edges {
            work.visit(1)?;
            work.allocate(192)?;
            events.entry(source.start).or_default().push((source, true));
            if let Some(end) = row.valid.end() {
                events.entry(end.0).or_default().push((source, false));
            }
        }
        let mut live = BTreeSet::new();
        self.slices.clear();
        for (at, delta) in events {
            for (source, insert) in delta {
                work.visit(1)?;
                if insert {
                    live.insert(source);
                } else {
                    live.remove(&source);
                }
            }
            let mut components = Components::default();
            for source in &live {
                work.visit(1)?;
                work.allocate(160)?;
                let row = &self.edges[source];
                let target =
                    object_node(row.object).ok_or(EngineError::Invalid("invalid sameAs target"))?;
                components
                    .links
                    .entry(row.subject)
                    .or_default()
                    .push((target, row.clone()));
                components
                    .links
                    .entry(target)
                    .or_default()
                    .push((row.subject, row.clone()));
            }
            for &root in components.links.keys() {
                if components.canonical.contains_key(&root) {
                    continue;
                }
                let mut members = vec![root];
                components.canonical.insert(root, root);
                let mut cursor = 0;
                while let Some(&node) = members.get(cursor) {
                    cursor += 1;
                    for (next, _) in &components.links[&node] {
                        work.visit(1)?;
                        if let std::collections::btree_map::Entry::Vacant(slot) =
                            components.canonical.entry(*next)
                        {
                            work.allocate(80)?;
                            slot.insert(root);
                            members.push(*next);
                        }
                    }
                }
                let cluster = if members.len() <= SMALL {
                    Cluster::Small(members)
                } else {
                    let mut fused = BTreeMap::new();
                    for member in members {
                        visit_direct(rows, member, |source, r| {
                            work.visit(1)?;
                            if r.predicate != predicate {
                                work.allocate(80)?;
                                fused.insert(*source, r.clone());
                            }
                            Ok(())
                        })?;
                    }
                    Cluster::Fused(fused)
                };
                components.clusters.insert(root, cluster);
            }
            self.slices.insert(at, Arc::new(components));
        }
        Ok(())
    }

    fn slice(&self, at: i64) -> Option<&Components> {
        self.slices
            .range(..=at)
            .next_back()
            .map(|(_, s)| s.as_ref())
    }

    pub(super) fn representative(&self, node: NodeId, at: i64) -> NodeId {
        self.slice(at)
            .and_then(|s| s.canonical.get(&node))
            .copied()
            .unwrap_or(node)
    }

    /// The caller has already grouped the two claims by pinned representative.
    pub(super) fn path_between(
        &self,
        a: NodeId,
        b: NodeId,
        at: i64,
        work: &mut Work<'_>,
    ) -> Result<Vec<Source>, EngineError> {
        if a == b {
            return Ok(Vec::new());
        }
        let s = self
            .slice(at)
            .ok_or(EngineError::Invalid("missing identity slice"))?;
        let parents = walk(&s.links, a, work, |_, _| Ok(true))?;
        let mut proof = Vec::new();
        let mut node = b;
        while node != a {
            work.visit(1)?;
            let (previous, edge) = parents
                .get(&node)
                .ok_or(EngineError::Invalid("disconnected identity claims"))?;
            work.allocate(size_of::<Source>())?;
            proof.push(Source::from(edge.as_ref()));
            node = *previous;
        }
        proof.reverse();
        Ok(proof)
    }

    pub(super) fn equivalent(
        &self,
        a: NodeId,
        b: NodeId,
        at: i64,
        work: &mut Work<'_>,
    ) -> Result<bool, EngineError> {
        work.visit(1)?;
        Ok(self.representative(a, at) == self.representative(b, at))
    }
}

fn live(row: &FactRecord, at: i64) -> bool {
    row.valid.start().0 <= at && row.valid.end().is_none_or(|end| at < end.0)
}

fn visit_direct(
    rows: &BTreeMap<Source, Row>,
    subject: NodeId,
    mut visitor: impl FnMut(&Source, &Row) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    // Source is sorted by (subject, predicate, object, valid_start).
    let first = Source {
        triple: super::Triple {
            subject,
            predicate: PredId::new(0),
            object: ontobase_traits::EncodedValue::node(NodeId::Concept(
                ontobase_traits::ConceptId::new(0, 0)
                    .map_err(|_| EngineError::Invalid("invalid minimum concept"))?,
            )),
        },
        start: i64::MIN,
    };
    for (source, row) in rows.range(first..) {
        if source.triple.subject != subject {
            break;
        }
        visitor(source, row)?;
    }
    Ok(())
}

impl Engine {
    fn visit_member_rows(
        &self,
        subject: NodeId,
        at: i64,
        mut visitor: impl FnMut(&FactRecord) -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        let index = &self.equivalence;
        let cluster = index
            .slice(at)
            .and_then(|s| s.clusters.get(s.canonical.get(&subject)?));
        let mut direct = |n| {
            visit_direct(&self.stated, n, |_, r| {
                if Some(r.predicate) != index.predicate {
                    visitor(r)?;
                }
                Ok(())
            })
        };
        match cluster {
            Some(Cluster::Fused(rows)) => rows.values().try_for_each(|r| visitor(r)),
            Some(Cluster::Small(members)) => members.iter().copied().try_for_each(direct),
            None => direct(subject),
        }
    }

    /// Internal input to batched SecurityEvaluator checks for a pinned view.
    /// This candidate set itself is privileged and must never reach the caller.
    pub(crate) fn alias_candidates(
        &self,
        subject: NodeId,
        at: i64,
        budget: &Budget,
    ) -> Result<Vec<FactRecord>, EngineError> {
        let mut work = Work::new(budget);
        self.alias_candidates_in(subject, at, &mut work)
    }
    pub(crate) fn alias_candidates_in(
        &self,
        subject: NodeId,
        at: i64,
        work: &mut Work<'_>,
    ) -> Result<Vec<FactRecord>, EngineError> {
        let mut result = BTreeMap::new();
        self.add_alias_candidates(subject, at, work, &mut result)?;
        Ok(result.into_values().collect())
    }

    fn add_alias_candidates(
        &self,
        subject: NodeId,
        at: i64,
        work: &mut Work<'_>,
        result: &mut BTreeMap<Source, FactRecord>,
    ) -> Result<(), EngineError> {
        let mut add = |row: &FactRecord, work: &mut Work<'_>| -> Result<(), EngineError> {
            work.visit(1)?;
            if live(row, at) && !self.source_quarantined(row, TimestampNs(at)) {
                let key = Source::from(row);
                if let std::collections::btree_map::Entry::Vacant(slot) = result.entry(key) {
                    work.allocate(2 * size_of::<FactRecord>())?;
                    slot.insert(row.clone());
                }
            }
            Ok(())
        };
        self.visit_member_rows(subject, at, |r| add(r, work))?;
        if let Some(s) = self.equivalence.slice(at) {
            walk(&s.links, subject, work, |row, work| {
                add(row, work)?;
                Ok(!self.source_quarantined(row, TimestampNs(at)))
            })?;
        }
        Ok(())
    }

    pub(crate) fn alias_history_candidates(
        &self,
        subject: NodeId,
        work: &mut Work<'_>,
    ) -> Result<Vec<FactRecord>, EngineError> {
        let mut rows = BTreeMap::new();
        for at in self.change_times(super::Span {
            start: i64::MIN,
            end: None,
        }) {
            work.visit(1)?;
            self.add_alias_candidates(subject, at, work, &mut rows)?;
        }
        Ok(rows.into_values().collect())
    }

    /// Expand the subject over authorized equality evidence at one valid
    /// instant. An equality assertion is an edge in the proof, never an
    /// implicit permission to disclose a different member's data.
    pub fn alias_facts(
        &self,
        subject: NodeId,
        at: i64,
        allowed: impl Fn(&FactRecord) -> bool,
        budget: &Budget,
    ) -> Result<Vec<AliasFact>, EngineError> {
        let mut work = Work::new(budget);
        self.alias_at(subject, at, allowed, &mut work)
    }

    pub(crate) fn alias_at(
        &self,
        subject: NodeId,
        at: i64,
        allowed: impl Fn(&FactRecord) -> bool,
        work: &mut Work<'_>,
    ) -> Result<Vec<AliasFact>, EngineError> {
        let readable =
            |row: &FactRecord| !self.source_quarantined(row, TimestampNs(at)) && allowed(row);
        let parents = if let Some(s) = self.equivalence.slice(at) {
            walk(&s.links, subject, work, |row, _| Ok(readable(row)))?
        } else {
            BTreeMap::new()
        };
        let mut result = Vec::new();
        self.visit_member_rows(subject, at, |row| {
            work.visit(1)?;
            if !live(row, at)
                || (row.subject != subject && !parents.contains_key(&row.subject))
                || !readable(row)
            {
                return Ok(());
            }
            let mut member = row.subject;
            let mut path = Vec::new();
            let mut trust = row.handle.trust;
            while member != subject {
                let (previous, via) = parents
                    .get(&member)
                    .ok_or(EngineError::Invalid("missing alias witness"))?;
                work.visit(1)?;
                work.allocate(size_of::<FactHandle>())?;
                path.push(via.handle.clone());
                trust = trust.combine(via.handle.trust);
                member = *previous;
            }
            path.reverse();
            work.allocate(size_of::<AliasFact>())?;
            result.push(AliasFact {
                fact: row.clone(),
                path,
                trust,
            });
            Ok(())
        })?;
        Ok(result)
    }

    /// On an elementary slice, both the equality graph and every certified
    /// grant are constant. Recompute authorized paths after each boundary.
    /// Coalesce unchanged witnesses so hidden changes cannot split outputs.
    pub(crate) fn alias_history(
        &self,
        subject: NodeId,
        grants: &BTreeMap<Source, Vec<ValidInterval>>,
        work: &mut Work<'_>,
    ) -> Result<Vec<AliasFact>, EngineError> {
        let mut times = BTreeSet::new();
        let mut insert_time = |at| -> Result<(), EngineError> {
            work.visit(1)?;
            if times.insert(at) {
                work.allocate(64)?;
            }
            Ok(())
        };
        for at in self.change_times(super::Span {
            start: i64::MIN,
            end: None,
        }) {
            insert_time(at)?;
        }
        for intervals in grants.values() {
            for &interval in intervals {
                insert_time(interval.start().0)?;
                if let Some(end) = interval.end() {
                    insert_time(end.0)?;
                }
            }
        }
        let mut times = times.into_iter().peekable();
        let mut output: Vec<AliasFact> = Vec::new();
        let mut latest: BTreeMap<Source, usize> = BTreeMap::new();
        while let Some(start) = times.next() {
            work.visit(1)?;
            let end = times.peek().copied().map(TimestampNs);
            let at = TimestampNs(start);
            let allowed = |row: &FactRecord| {
                grants.get(&Source::from(row)).is_some_and(|spans| {
                    let i = spans.partition_point(|v| v.start() <= at);
                    i > 0 && spans[i - 1].contains(at)
                })
            };
            for mut row in self.alias_at(subject, start, allowed, work)? {
                let slot = Source::from(&row.fact);
                let mut from = at;
                if let Some(&index) = latest.get(&slot) {
                    let prior = &mut output[index];
                    if prior.fact.valid.end() == Some(at) && prior.path == row.path {
                        from = prior.fact.valid.start();
                        prior.fact.valid = ValidInterval::new(from, end)
                            .map_err(|_| EngineError::Invalid("alias interval"))?;
                        continue;
                    }
                }
                work.derive()?;
                work.allocate(96)?;
                row.fact.valid = ValidInterval::new(from, end)
                    .map_err(|_| EngineError::Invalid("alias interval"))?;
                latest.insert(slot, output.len());
                output.push(row);
            }
        }
        Ok(output)
    }
}

/// A deterministic, shortest permitted witness per reachable member. An
/// inaccessible edge never marks its neighbor visited, so an authorized
/// alternative path can still establish reachability.
fn walk(
    links: &BTreeMap<NodeId, Vec<Edge>>,
    subject: NodeId,
    work: &mut Work<'_>,
    mut permit: impl FnMut(&FactRecord, &mut Work<'_>) -> Result<bool, EngineError>,
) -> Result<BTreeMap<NodeId, Edge>, EngineError> {
    let mut parents = BTreeMap::new();
    let mut queue = VecDeque::from([(subject, 0)]);
    while let Some((member, depth)) = queue.pop_front() {
        work.visit(1)?;
        for (target, row) in links.get(&member).into_iter().flatten() {
            work.visit(1)?;
            if permit(row, work)? && *target != subject && !parents.contains_key(target) {
                work.depth(depth + 1)?;
                work.allocate(112)?;
                parents.insert(*target, (member, row.clone()));
                queue.push_back((*target, depth + 1));
            }
        }
    }
    Ok(parents)
}
