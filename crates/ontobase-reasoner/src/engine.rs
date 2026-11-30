//! Boolean incremental materialisation of a fixed, compiled rule set.
//!
//! Each live source endpoint partitions business time into half-open slices.
//! Adjacent slices initially share their old materialisation. Within a slice,
//! explicit rows and grounded rule instances are separate supports. Recursive
//! premises reference conclusions, never unrolled paths around a cycle.
mod arrangement;
mod budget;
mod explain;
mod index;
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
use ontobase_traits::{ChangeKind, FactChange, FactKind, FactRecord, ValidInterval};
use slice::Slice;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Span {
    pub start: i64,
    pub end: Option<i64>,
}

impl From<ValidInterval> for Span {
    fn from(value: ValidInterval) -> Self {
        Self {
            start: value.start().0,
            end: value.end().map(|t| t.0),
        }
    }
}

/// One physical Stated slot (branch and tenant are bound by the session).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub(crate) struct Source {
    triple: Triple,
    start: i64,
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
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
enum Token {
    Source(Source),
    Derived(Triple),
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
    stated: BTreeMap<Source, Arc<FactRecord>>,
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
        let mut work = Work::new(budget);
        if self.program.is_some_and(|id| id != program.fingerprint()) {
            return Err(EngineError::Invalid(
                "rebuild required for changed schema or rules",
            ));
        }
        if self.program.is_none() {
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
        for change in changes {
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
        for (slot, next) in updates {
            let old = self.stated.remove(&slot);
            if program.subscriptions(slot.triple.predicate).is_empty() {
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
        for (point, delta) in deltas {
            let end = self
                .slices
                .range((Excluded(point), Unbounded))
                .next()
                .map(|(&at, _)| at);
            let slice = self
                .slices
                .get_mut(&point)
                .ok_or(EngineError::Invalid("missing temporal slice"))?;
            let slice = Arc::make_mut(slice);
            if !delta.minus.is_empty() || !delta.plus.is_empty() {
                slice.apply(program, delta.minus, delta.plus, &mut work)?;
            }
            slice.refresh_provenance(
                &self.stated,
                &self.factors,
                &self.rule_strata,
                &delta.revised,
                &mut work,
            )?;
            for key in std::mem::take(&mut work.stats.touched) {
                work.visit(1)?;
                let spans = self.coverage.entry(key).or_default();
                update_coverage(spans, Span { start: point, end }, slice.contains(&key))?;
                if spans.is_empty() {
                    self.coverage.remove(&key);
                }
                touched.insert(key);
            }
        }
        work.stats.touched = touched;
        for point in obsolete {
            if self.endpoints.get(&point) == Some(&0) {
                self.endpoints.remove(&point);
                self.slices.remove(&point);
            }
        }
        Ok(work.finish())
    }

    pub(crate) fn rule_weight(&self, index: usize) -> Result<RuleWeight, EngineError> {
        self.weights
            .get(index)
            .copied()
            .ok_or(EngineError::Invalid("unknown witness rule weight"))
    }

    pub fn inferred_for(&self, triple: &Triple) -> Vec<Span> {
        self.coverage
            .get(triple)
            .into_iter()
            .flat_map(|spans| spans.iter().map(|(&start, &end)| Span { start, end }))
            .collect()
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
