//! Boolean incremental materialisation of a fixed, compiled rule set.
//!
//! Each live source endpoint partitions business time into half-open slices.
//! Adjacent slices initially share their old materialisation. Within a slice,
//! explicit rows and grounded rule instances are separate supports. Recursive
//! premises reference conclusions, never unrolled paths around a cycle.
mod arrangement;
mod budget;
pub mod conflicts;
pub mod equivalence;
mod explain;
mod index;
mod predicates;
mod proof;
mod provenance;
mod slice;
#[cfg(test)]
mod tests;

pub use budget::{Budget, EngineError, Stats};
pub use proof::{Premise, Proof};
pub use provenance::{PolicyFactor, SupportCounts};

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound::{Excluded, Unbounded},
    sync::Arc,
};

use crate::{
    program::{Program, RuleWeight, Triple},
    semiring::Scores,
};
pub(crate) use budget::Work;
use ontobase_traits::{Bytes, ChangeKind, FactChange, FactKind, FactRecord, RdfMemberChange};
pub(crate) use predicates::PredicateRows;
use slice::Slice;

pub use ontobase_traits::ReasoningSpan as Span;

/// One proof leaf. Its fact identity distinguishes independently authorized
/// assertions that have the same typed triple and business start.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub(crate) struct Source {
    pub(crate) triple: Triple,
    pub(crate) start: i64,
    pub(crate) id: u64,
}

impl From<&FactRecord> for Source {
    fn from(f: &FactRecord) -> Self {
        Self {
            triple: Triple {
                subject: f.subject,
                predicate: f.predicate,
                object: f.object,
            },
            start: f.valid.start().0,
            id: u64::from_be_bytes(f.handle.id.to_be_bytes()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
enum Token {
    Source(Source),
    Derived(Triple),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Inputs {
    Journal,
    /// Authorization can clip two independently stored intervals to the same
    /// start. These are simultaneous roots, not successive slot writes.
    Snapshot,
}

impl Token {
    fn triple(self) -> Triple {
        match self {
            Self::Source(s) => s.triple,
            Self::Derived(t) => t,
        }
    }
}

/// Alternating insert/retract of a physical slot is normalized before any
/// stratum runs. A change of business end only touches the symmetric
/// difference of the old and new intervals.
#[derive(Clone, Default)]
pub struct Engine {
    has_constraints: bool,
    equivalence: equivalence::EquivalenceIndex,
    stated: BTreeMap<Source, Arc<FactRecord>>,
    pub(crate) predicates: PredicateRows<Source>,
    // Only ordinary mutations address a whole native slot. RDF mutations
    // address their member, including when there is no current native row.
    native: BTreeMap<(Triple, i64), Source>,
    rdf_terms: BTreeMap<Source, Bytes>,
    endpoints: BTreeMap<i64, usize>,
    slices: BTreeMap<i64, Arc<Slice>>,
    coverage: BTreeMap<Triple, BTreeMap<i64, Option<i64>>>,
    rule_names: Arc<[String]>,
    weights: Arc<[RuleWeight]>,
    factors: Arc<[Scores]>,
    rule_strata: Arc<[usize]>,
    program: Option<[u8; 32]>,
    tenant: Option<ontobase_traits::TenantId>,
}

impl Engine {
    pub(crate) fn source_index(&self) -> &BTreeMap<Source, Arc<FactRecord>> {
        &self.stated
    }
    pub(crate) fn source_for(&self, slot: &Source) -> Option<&FactRecord> {
        self.stated.get(slot).map(Arc::as_ref)
    }
    pub(crate) fn member_terms(&self, slot: &Source) -> Option<&Bytes> {
        self.rdf_terms.get(slot)
    }
    pub(crate) fn change_times(&self, span: Span) -> impl Iterator<Item = i64> + '_ {
        std::iter::once(span.start).chain(
            self.slices
                .range((Excluded(span.start), span.end.map_or(Unbounded, Excluded)))
                .map(|(&t, _)| t),
        )
    }
    pub fn stated(&self) -> Vec<FactRecord> {
        self.stated.values().map(|r| r.as_ref().clone()).collect()
    }

    /// Apply to an unpublished draft. On error discard the draft and reopen the
    /// last committed checkpoint. This avoids cloning every unrelated join
    /// arrangement just to prepare a microbatch.
    pub fn apply(
        &mut self,
        program: &Program,
        changes: &[FactChange],
        budget: &Budget,
    ) -> Result<Stats, EngineError> {
        self.apply_members(program, changes, &[], budget)
    }

    pub(crate) fn apply_members(
        &mut self,
        program: &Program,
        changes: &[FactChange],
        members: &[RdfMemberChange],
        budget: &Budget,
    ) -> Result<Stats, EngineError> {
        let mut work = Work::new(budget);
        self.apply_with_work(program, changes, members, Inputs::Journal, &mut work)?;
        Ok(work.finish())
    }

    pub(crate) fn load_snapshot(
        &mut self,
        program: &Program,
        changes: &[FactChange],
        members: &[RdfMemberChange],
        budget: &Budget,
    ) -> Result<Stats, EngineError> {
        let mut work = Work::new(budget);
        self.apply_with_work(program, changes, members, Inputs::Snapshot, &mut work)?;
        Ok(work.finish())
    }

    fn apply_with_work(
        &mut self,
        program: &Program,
        changes: &[FactChange],
        members: &[RdfMemberChange],
        inputs: Inputs,
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        if self.program.is_some_and(|id| id != program.fingerprint()) {
            return Err(EngineError::Invalid(
                "rebuild required for changed schema or rules",
            ));
        }
        if self.program.is_none() {
            self.has_constraints = program.has_constraints();
            self.program = Some(program.fingerprint());
            self.rule_names = program.rules().iter().map(|r| r.id.clone()).collect();
            self.weights = (0..self.rule_names.len())
                .map(|i| program.weight(i))
                .collect();
            self.factors = self
                .weights
                .iter()
                .copied()
                .map(Scores::from_rule)
                .collect();
            let mut strata = vec![0; self.rule_names.len()];
            for (stratum, rules) in program.strata().iter().enumerate() {
                for &index in &rules.rules {
                    strata[index] = stratum;
                }
            }
            self.rule_strata = strata.into();
        }
        let mut updates = BTreeMap::new();
        for (change, terms) in changes
            .iter()
            .map(|c| (c, None))
            .chain(members.iter().map(|m| (&m.change, Some(&m.terms))))
        {
            work.visit(1)?;
            if change.fact.handle.kind != FactKind::Stated {
                return Err(EngineError::Invalid("input must contain Stated rows"));
            }
            let tenant = change.fact.handle.tenant;
            if self.tenant.is_some_and(|t| t != tenant) {
                return Err(EngineError::Invalid("mixed tenants in reasoner scope"));
            }
            self.tenant = Some(tenant);
            let slot = Source::from(&change.fact);
            if inputs == Inputs::Snapshot
                && (change.kind != ChangeKind::Insert || updates.contains_key(&slot))
            {
                return Err(EngineError::Invalid(
                    "snapshot contains a duplicate or retracted root",
                ));
            }
            let native_slot = (slot.triple, slot.start);
            if let Some(terms) = terms {
                if self.native.get(&native_slot) == Some(&slot) {
                    return Err(EngineError::Invalid(
                        "RDF member shares a native fact identity",
                    ));
                }
                if self.rdf_terms.get(&slot).is_some_and(|old| old != terms) {
                    return Err(EngineError::Invalid("RDF member terms changed"));
                }
                match change.kind {
                    ChangeKind::Insert => {
                        work.allocate(size_of::<Source>() + terms.len())?;
                        self.rdf_terms.insert(slot, terms.clone());
                    }
                    ChangeKind::Retract => {
                        self.rdf_terms.remove(&slot);
                    }
                }
            } else if inputs == Inputs::Journal {
                // Legacy writes replace the native row even when the caller
                // supplies a different FactId, without touching RDF siblings.
                match change.kind {
                    ChangeKind::Insert => {
                        if self.rdf_terms.contains_key(&slot) {
                            return Err(EngineError::Invalid(
                                "native fact shares an RDF member identity",
                            ));
                        }
                        if let Some(old) = self.native.insert(native_slot, slot)
                            && old != slot
                        {
                            updates.insert(old, None);
                        }
                    }
                    ChangeKind::Retract => {
                        if let Some(old) = self.native.remove(&native_slot) {
                            updates.insert(old, None);
                        }
                        continue;
                    }
                }
            }
            let value = match change.kind {
                ChangeKind::Insert => Some(Arc::new(change.fact.clone())),
                ChangeKind::Retract => None,
            };
            updates.insert(slot, value);
        }
        let mut removals = Vec::new();
        let mut additions = Vec::new();
        let mut revisions = Vec::new();
        let mut obsolete = BTreeSet::new();
        let equality_inputs = if program.same_as().is_some() {
            work.allocate(updates.len().saturating_mul(size_of::<Source>()))?;
            Some(updates.keys().copied().collect::<Vec<_>>())
        } else {
            None
        };
        for (slot, next) in updates {
            let old = self.stated.remove(&slot);
            match (&old, &next) {
                (None, Some(_)) => {
                    work.allocate(size_of::<Source>() + 128)?;
                    self.predicates.insert(slot.triple, slot);
                }
                (Some(_), None) => self.predicates.remove(slot.triple, &slot),
                _ => {}
            }
            if !program.observes(slot.triple.predicate)
                && !program.governs(slot.triple.predicate)
                && !(program.has_constraints() && Some(slot.triple.predicate) == program.same_as())
            {
                if let Some(record) = next {
                    self.stated.insert(slot, record);
                }
                continue;
            }
            for old in old.iter() {
                let span = Span::from(old.valid);
                for point in std::iter::once(span.start).chain(span.end) {
                    let count = self
                        .endpoints
                        .get_mut(&point)
                        .ok_or(EngineError::Invalid("missing temporal endpoint"))?;
                    *count -= 1;
                    if *count == 0 {
                        obsolete.insert(point);
                    }
                }
            }
            if let Some(next) = &next {
                let span = Span::from(next.valid);
                for point in std::iter::once(span.start).chain(span.end) {
                    *self.endpoints.entry(point).or_default() += 1;
                    if !self.slices.contains_key(&point) {
                        let previous = self
                            .slices
                            .range(..point)
                            .next_back()
                            .map(|(_, previous)| previous.clone())
                            .unwrap_or_default();
                        self.slices.insert(point, previous);
                    }
                }
                self.stated.insert(slot, next.clone());
            }
            // A rule instance refers to the exact source slot. Replacing the
            // metadata in that slot updates every proof's leaf atomically.
            match (old.as_ref(), next.as_ref()) {
                (None, Some(record)) => additions.push((slot, Span::from(record.valid))),
                (Some(record), None) => removals.push((slot, Span::from(record.valid))),
                (Some(old), Some(new)) => {
                    let old_end = old.valid.end().map(|t| t.0);
                    let new_end = new.valid.end().map(|t| t.0);
                    if old.confidence != new.confidence || old.handle != new.handle {
                        let overlap_end = match (old_end, new_end) {
                            (Some(a), Some(b)) => Some(a.min(b)),
                            (a, b) => a.or(b),
                        };
                        revisions.push((
                            slot,
                            Span {
                                start: slot.start,
                                end: overlap_end,
                            },
                        ));
                    }
                    if old_end != new_end {
                        if let Some(start) = new_end.filter(|&end| old_end.is_none_or(|t| end < t))
                        {
                            removals.push((
                                slot,
                                Span {
                                    start,
                                    end: old_end,
                                },
                            ));
                        } else if let Some(start) = old_end {
                            additions.push((
                                slot,
                                Span {
                                    start,
                                    end: new_end,
                                },
                            ));
                        }
                    }
                }
                (None, None) => {}
            }
        }
        #[derive(Default)]
        struct SliceDelta {
            minus: Vec<Token>,
            plus: Vec<Token>,
            revised: Vec<Token>,
        }
        enum Change {
            Retract,
            Insert,
            Revise,
        }
        let mut deltas: BTreeMap<i64, SliceDelta> = BTreeMap::new();
        for (kind, updates) in [
            (Change::Retract, removals),
            (Change::Insert, additions),
            (Change::Revise, revisions),
        ] {
            for (slot, span) in updates {
                let end = span.end.map(Excluded).unwrap_or(Unbounded);
                for (&point, _) in self
                    .slices
                    .range((std::ops::Bound::Included(span.start), end))
                {
                    work.visit(1)?;
                    let delta = deltas.entry(point).or_default();
                    match kind {
                        Change::Retract => &mut delta.minus,
                        Change::Insert => &mut delta.plus,
                        Change::Revise => &mut delta.revised,
                    }
                    .push(Token::Source(slot));
                }
            }
        }
        let mut touched = BTreeSet::new();
        if let Some((predicate, keys)) = program.same_as().zip(equality_inputs) {
            self.equivalence
                .update(predicate, &self.stated, &keys, work)?;
        }
        for (point, delta) in deltas {
            let end = self
                .slices
                .range((Excluded(point), Unbounded))
                .next()
                .map(|(&at, _)| at);
            let mut stored = self
                .slices
                .remove(&point)
                .ok_or(EngineError::Invalid("missing temporal slice"))?;
            let slice = Arc::make_mut(&mut stored);
            let previous = program
                .has_constraints()
                .then(|| slice.effective().live.clone());
            if program.has_constraints() {
                for t in &delta.minus {
                    if let Token::Source(s) = t {
                        slice.sources.remove(s);
                    }
                }
                for t in &delta.plus {
                    if let Token::Source(s) = t {
                        slice.sources.insert(*s);
                    }
                }
            }
            if !delta.minus.is_empty() || !delta.plus.is_empty() {
                slice.apply(program, delta.minus, delta.plus, work)?;
            }
            slice.refresh_provenance(
                &self.stated,
                &self.factors,
                &self.rule_strata,
                &delta.revised,
                work,
            )?;
            if let Some(previous) = previous {
                let was_quarantined = slice.quarantine.is_some();
                slice.quarantine = self.evaluate_constraints(program, slice, point, work)?;
                if was_quarantined || slice.quarantine.is_some() {
                    let now = &slice.effective().live;
                    work.stats.touched.clear();
                    for key in previous.iter().chain(now.iter()) {
                        work.visit(1)?;
                        work.stats.annotation_keys.insert(*key);
                        if previous.contains(key) != now.contains(key) {
                            work.stats.touched.insert(*key);
                        }
                    }
                }
            }
            for key in std::mem::take(&mut work.stats.touched) {
                work.visit(1)?;
                let spans = self.coverage.entry(key).or_default();
                update_coverage(
                    spans,
                    Span { start: point, end },
                    slice.effective().contains(&key),
                )?;
                if spans.is_empty() {
                    self.coverage.remove(&key);
                }
                touched.insert(key);
            }
            self.slices.insert(point, stored);
        }
        work.stats.touched = touched;
        for point in obsolete {
            if self.endpoints.get(&point) == Some(&0) {
                self.endpoints.remove(&point);
                self.slices.remove(&point);
            }
        }
        Ok(())
    }

    pub(crate) fn rule_weight(&self, index: usize) -> Result<RuleWeight, EngineError> {
        self.weights
            .get(index)
            .copied()
            .ok_or(EngineError::Invalid("unknown witness rule weight"))
    }

    pub fn inferred_for(&self, triple: &Triple) -> Vec<Span> {
        self.inferred_spans(triple).collect()
    }

    pub(crate) fn inferred_spans(&self, triple: &Triple) -> impl Iterator<Item = Span> + '_ {
        self.coverage
            .get(triple)
            .into_iter()
            .flat_map(|spans| spans.iter().map(|(&start, &end)| Span { start, end }))
    }

    /// A normalized read projection; materialised witnesses remain independent.
    pub fn inferred(&self) -> Vec<(Triple, Span)> {
        self.coverage
            .iter()
            .flat_map(|(&key, spans)| {
                spans
                    .iter()
                    .map(move |(&start, &end)| (key, Span { start, end }))
            })
            .collect()
    }
}

/// The boolean state changed throughout exactly one endpoint slice. Maintain
/// the read projection by merging at most two neighbours or splitting one
/// covering span. Other keys and other business-time spans are untouched.
fn update_coverage(
    spans: &mut BTreeMap<i64, Option<i64>>,
    delta: Span,
    add: bool,
) -> Result<(), EngineError> {
    let old = spans
        .range(..=delta.start)
        .next_back()
        .map(|(&s, &e)| (s, e));
    if add {
        let mut start = delta.start;
        let mut end = delta.end;
        if let Some((s, Some(e))) = old
            && e == start
        {
            start = s;
            spans.remove(&s);
        }
        if let Some(e) = end
            && let Some(adjacent) = spans.remove(&e)
        {
            end = adjacent;
        }
        spans.insert(start, end);
    } else {
        let (s, e) = old.ok_or(EngineError::Invalid("retracting uncovered time slice"))?;
        spans.remove(&s);
        if s < delta.start {
            spans.insert(s, Some(delta.start));
        }
        if let Some(hi) = delta.end
            && e.is_none_or(|end| hi < end)
        {
            spans.insert(hi, e);
        }
    }
    Ok(())
}
