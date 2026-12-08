//! Two-sided visibility includes any equality edges or competing proof
//! routes which can change the existence or resolution of a conflict.
use super::{
    Budget, ConflictRecord, Engine, EngineError, FactRecord, Program, Span, TimestampNs, Work,
};
use std::ops::Bound::{Excluded, Unbounded};

impl Engine {
    /// Include equality edges and alternative groundings, even when they
    /// suppress a pair in the trusted view. Historical endpoints are needed
    /// to coalesce the interval visible to this caller.
    pub fn conflict_candidates(
        &self,
        program: &Program,
        _at: TimestampNs,
        budget: &Budget,
    ) -> Result<Vec<FactRecord>, EngineError> {
        let mut work = Work::new(budget);
        let mut rows = Vec::new();
        if program.has_constraints() {
            for row in self.stated.values() {
                work.visit(1)?;
                if observes_constraint(program, row) {
                    work.allocate(192)?;
                    rows.push(row.as_ref().clone());
                }
            }
        }
        Ok(rows)
    }

    pub fn conflicts(
        &self,
        program: &Program,
        at: TimestampNs,
        allowed: impl Fn(&FactRecord) -> bool,
        budget: &Budget,
    ) -> Result<Vec<ConflictRecord>, EngineError> {
        if !program.has_constraints() {
            return Ok(vec![]);
        }
        if self.program.is_some_and(|id| id != program.fingerprint()) {
            return Err(EngineError::Invalid(
                "conflict schema does not match pinned program",
            ));
        }
        let mut work = Work::new(budget);
        let mut restricted = false;
        for row in self.stated.values() {
            work.visit(1)?;
            if observes_constraint(program, row) && !allowed(row) {
                restricted = true;
                break;
            }
        }
        if !restricted {
            return self.diagnostic_view(at, &mut work);
        }
        // An undisclosed sameAs edge may resolve a public pair, or a private
        // high-scoring root may change the chosen winner. Filtering globally
        // computed diagnostics afterwards would disclose those hidden inputs.
        let mut overlay = Engine::default();
        let mut changes = Vec::new();
        let mut members = Vec::new();
        for (source, row) in &self.stated {
            work.visit(1)?;
            if observes_constraint(program, row) && allowed(row) {
                work.allocate(192)?;
                let change = ontobase_traits::FactChange {
                    kind: ontobase_traits::ChangeKind::Insert,
                    fact: row.as_ref().clone(),
                };
                if let Some(terms) = self.rdf_terms.get(source) {
                    members.push(ontobase_traits::RdfMemberChange {
                        change,
                        terms: terms.clone(),
                    });
                } else {
                    changes.push(change);
                }
            }
        }
        overlay.apply_with_work(
            program,
            &changes,
            &members,
            crate::engine::Inputs::Snapshot,
            &mut work,
        )?;
        overlay.diagnostic_view(at, &mut work)
    }

    /// Internal trusted view. Callers exposing these records must first build
    /// an engine entirely from roots authorized for this request.
    pub(crate) fn diagnostic_view(
        &self,
        at: TimestampNs,
        work: &mut Work<'_>,
    ) -> Result<Vec<ConflictRecord>, EngineError> {
        let Some((&start, slice)) = self.slices.range(..=at.0).next_back() else {
            return Ok(vec![]);
        };
        let Some(q) = slice.quarantine.as_ref() else {
            return Ok(vec![]);
        };
        let mut records = Vec::new();
        for d in &q.diagnostics {
            let mut leaves = [Vec::new(), Vec::new()];
            for (slots, ids) in d.leaves.iter().zip(&mut leaves) {
                for s in slots {
                    work.visit(1)?;
                    let f = self
                        .stated
                        .get(s)
                        .ok_or(EngineError::Invalid("missing diagnostic premise"))?;

                    work.allocate(size_of::<ontobase_traits::FactId>())?;
                    ids.push(f.handle.id);
                }
            }

            let mut lo = start;
            let mut end = None;
            for (&previous, s) in self.slices.range(..start).rev() {
                work.visit(1)?;
                if !s
                    .quarantine
                    .as_ref()
                    .is_some_and(|q| q.diagnostics.contains(d))
                {
                    break;
                }
                lo = previous;
            }
            for (&next, s) in self.slices.range((Excluded(start), Unbounded)) {
                work.visit(1)?;
                if !s
                    .quarantine
                    .as_ref()
                    .is_some_and(|q| q.diagnostics.contains(d))
                {
                    end = Some(next);
                    break;
                }
            }
            let [left_evidence, right_evidence] = leaves;
            records.push(ConflictRecord {
                kind: d.kind,
                left: d.left,
                right: d.right,
                policy: d.policy,
                quarantined: d.quarantined,
                valid: Span { start: lo, end },
                left_evidence,
                right_evidence,
            });
        }
        records.sort();
        records.dedup();
        Ok(records)
    }
}

fn observes_constraint(program: &Program, row: &FactRecord) -> bool {
    program.governs(row.predicate)
        || program.observes(row.predicate)
        || Some(row.predicate) == program.same_as()
}
