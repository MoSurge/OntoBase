use crate::program::Triple;
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};
use thiserror::Error;

pub use ontobase_traits::ReasoningBudget as Budget;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error(
        "reasoning budget {resource} exceeded at rule {rule:?} in stratum {stratum:?}: {used} > {limit}"
    )]
    Budget {
        resource: &'static str,
        limit: usize,
        used: usize,
        stratum: Option<usize>,
        rule: Option<usize>,
    },
    #[error("invalid reasoning state: {0}")]
    Invalid(&'static str),
}

#[derive(Debug, Default)]
pub struct Stats {
    pub candidates: usize,
    pub derived: usize,
    pub depth: usize,
    pub bytes: usize,
    pub elapsed: Duration,
    /// Heads whose Boolean business-time coverage changed.
    pub touched: BTreeSet<Triple>,
    /// Heads whose evidence or scores were re-evaluated on at least one
    /// slice. This can change while coverage and the inferred FactId stay fixed.
    pub annotation_keys: BTreeSet<Triple>,
}

pub(crate) struct Work<'a> {
    budget: &'a Budget,
    start: Instant,
    pub stats: Stats,
    pub stratum: Option<usize>,
    pub rule: Option<usize>,
    // All changed direct support rows, even where boolean coverage is stable.
    pub(super) changed_supports: BTreeSet<Triple>,
}

impl<'a> Work<'a> {
    pub(crate) fn remaining(&self) -> Budget {
        Budget {
            max_candidates: self
                .budget
                .max_candidates
                .saturating_sub(self.stats.candidates),
            max_bytes: self.budget.max_bytes.saturating_sub(self.stats.bytes),
            max_derived: self.budget.max_derived.saturating_sub(self.stats.derived),
            timeout: self.budget.timeout.saturating_sub(self.start.elapsed()),
            ..*self.budget
        }
    }
    pub fn new(budget: &'a Budget) -> Self {
        Self {
            budget,
            start: Instant::now(),
            stats: Stats::default(),
            stratum: None,
            rule: None,
            changed_supports: BTreeSet::new(),
        }
    }
    fn check(&self, resource: &'static str, used: usize, limit: usize) -> Result<(), EngineError> {
        if used > limit {
            Err(EngineError::Budget {
                resource,
                limit,
                used,
                stratum: self.stratum,
                rule: self.rule,
            })
        } else {
            Ok(())
        }
    }
    pub fn visit(&mut self, n: usize) -> Result<(), EngineError> {
        self.stats.candidates = self.stats.candidates.saturating_add(n);
        self.check(
            "candidates",
            self.stats.candidates,
            self.budget.max_candidates,
        )?;
        if self.start.elapsed() >= self.budget.timeout {
            return Err(EngineError::Budget {
                resource: "time (µs)",
                used: self.start.elapsed().as_micros().min(usize::MAX as u128) as usize,
                limit: self.budget.timeout.as_micros().min(usize::MAX as u128) as usize,
                stratum: self.stratum,
                rule: self.rule,
            });
        }
        Ok(())
    }
    pub fn depth(&mut self, depth: usize) -> Result<(), EngineError> {
        self.stats.depth = self.stats.depth.max(depth);
        self.check("depth", depth, self.budget.max_depth)
    }
    pub fn derive(&mut self) -> Result<(), EngineError> {
        self.stats.derived = self.stats.derived.saturating_add(1);
        self.check("derivations", self.stats.derived, self.budget.max_derived)
    }
    pub fn allocate(&mut self, bytes: usize) -> Result<(), EngineError> {
        self.stats.bytes = self.stats.bytes.saturating_add(bytes);
        self.check("workspace bytes", self.stats.bytes, self.budget.max_bytes)
    }
    pub(super) fn mark_support_change(&mut self, head: Triple) -> Result<(), EngineError> {
        if !self.changed_supports.contains(&head) {
            self.allocate(256)?;
            self.changed_supports.insert(head);
        }
        Ok(())
    }
    pub fn finish(mut self) -> Stats {
        self.stats.elapsed = self.start.elapsed();
        self.stats
    }
}
