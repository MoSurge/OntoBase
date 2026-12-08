//! Request-local Magic Sets and hypothetical updates at a pinned point in time.
//! Only bound Stated index probes and read-only dictionary lookups reach storage.
mod magic;
mod reader;
#[cfg(test)]
mod tests;
use crate::{
    engine::{Budget, Engine, EngineError, Source, Stats, Work},
    program::{Program, Triple},
};
use ontobase_metamodel::{
    CompiledOntology,
    validation::{ValidationBudget, ValidationError, validate_stated_with_texts},
};
use ontobase_traits::*;
pub use ontobase_traits::{OverlayDelta, SandboxOutcome, SandboxRequest};
use reader::Inputs;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct Demand {
    pub predicate: PredId,
    pub subject: Option<EncodedValue>,
    pub object: Option<EncodedValue>,
}
impl Demand {
    fn matches(self, triple: Triple) -> bool {
        self.predicate == triple.predicate
            && self
                .subject
                .is_none_or(|s| s == EncodedValue::node(triple.subject))
            && self.object.is_none_or(|o| o == triple.object)
    }
}
fn node(v: EncodedValue) -> Option<NodeId> {
    NodeId::from_be_bytes(v.as_bytes().try_into().ok()?).ok()
}
fn triple(f: &FactRecord) -> Triple {
    Triple {
        subject: f.subject,
        predicate: f.predicate,
        object: f.object,
    }
}
fn invalid(reason: &'static str) -> Error {
    Error::InvalidInput {
        field: "sandbox",
        reason: reason.into(),
    }
}
struct Limits {
    epoch: CommitEpoch,
    budget: Budget,
    start: Instant,
    steps: usize,
    bytes: usize,
    derived: usize,
}
impl Limits {
    fn new(epoch: CommitEpoch, budget: Budget) -> Self {
        Self {
            epoch,
            budget,
            start: Instant::now(),
            steps: 0,
            bytes: 0,
            derived: 0,
        }
    }
    fn charge(&mut self, steps: usize, bytes: usize) -> Result<()> {
        if self.start.elapsed() >= self.budget.timeout {
            return Err(Error::Timeout {
                operation: "what_if",
                timeout: self.budget.timeout,
            });
        }
        self.steps = self.steps.saturating_add(steps);
        self.bytes = self.bytes.saturating_add(bytes);
        for (resource, used, limit) in [
            ("candidates", self.steps, self.budget.max_candidates),
            ("bytes", self.bytes, self.budget.max_bytes),
        ] {
            if used > limit {
                return Err(self.exceeded(resource, limit));
            }
        }
        Ok(())
    }
    fn exceeded(&self, resource: &'static str, limit: usize) -> Error {
        Error::ReasoningBudget {
            epoch: self.epoch,
            stratum: None,
            rule: None,
            resource,
            used: limit.saturating_add(1),
            limit,
        }
    }
    fn derive(&mut self, n: usize) -> Result<()> {
        self.derived = self.derived.saturating_add(n);
        if self.derived > self.budget.max_derived {
            return Err(self.exceeded("derivations", self.budget.max_derived));
        }
        Ok(())
    }
    fn account(&mut self, stats: Stats) -> Result<()> {
        self.derive(stats.derived)?;
        self.charge(stats.candidates, stats.bytes)
    }
    fn remaining(&self) -> Budget {
        Budget {
            max_candidates: self.budget.max_candidates.saturating_sub(self.steps),
            max_bytes: self.budget.max_bytes.saturating_sub(self.bytes),
            max_derived: self.budget.max_derived.saturating_sub(self.derived),
            timeout: self.budget.timeout.saturating_sub(self.start.elapsed()),
            ..self.budget
        }
    }
    fn error(&self, e: EngineError) -> Error {
        match e {
            EngineError::Budget {
                resource: "workspace bytes",
                ..
            } => self.exceeded("bytes", self.budget.max_bytes),
            EngineError::Budget {
                resource, limit, ..
            } => self.exceeded(
                resource,
                match resource {
                    "candidates" => self.budget.max_candidates,
                    "bytes" => self.budget.max_bytes,
                    "derivations" => self.budget.max_derived,
                    _ => limit,
                },
            ),
            _ => Error::Backend {
                operation: "sandbox reasoning",
                source: Box::new(e),
            },
        }
    }
}
type Rows = BTreeMap<Source, FactRecord>;

#[cfg(test)]
pub(crate) async fn simulate(
    program: &Program,
    ontology: &CompiledOntology,
    storage: &dyn StorageBackend,
    security: &dyn SecurityEvaluator,
    ctx: &AuthContext,
    request: &SandboxRequest,
) -> Result<SandboxOutcome> {
    Ok(simulate_with_texts(
        program,
        ontology,
        storage,
        security,
        ctx,
        request,
        &BTreeMap::new(),
    )
    .await?
    .outcome)
}
pub(crate) async fn simulate_with_texts(
    program: &Program,
    ontology: &CompiledOntology,
    storage: &dyn StorageBackend,
    security: &dyn SecurityEvaluator,
    ctx: &AuthContext,
    request: &SandboxRequest,
    texts: &BTreeMap<u64, String>,
) -> Result<SandboxEvidence> {
    let at = ctx
        .snapshot
        .valid_at
        .ok_or_else(|| invalid("a fixed valid time is required"))?;
    let goal = Demand {
        subject: request.goal.subject.map(EncodedValue::node),
        predicate: request.goal.predicate,
        object: request.goal.object,
    };
    if goal.subject.is_none() && goal.object.is_none() {
        return Err(invalid("bind a goal subject or object"));
    }
    let mut limits = Limits::new(ctx.snapshot.commit, request.budget);
    let mut inputs = Inputs::new(storage, ctx, security, at);
    inputs.prepare(&request.delta, &mut limits).await?;
    let validation = ValidationBudget {
        max_work: limits
            .remaining()
            .max_candidates
            .min(limits.remaining().max_bytes / 128),
        max_path_steps: request.budget.max_depth,
    };
    let writes = WriteBatch {
        changes: request.delta.changes.clone(),
        properties: vec![],
    };
    let (violations, shacl_work, shacl_trust) =
        validate_stated_with_texts(ontology, storage, ctx, security, &writes, validation, texts)
            .await
            .map_err(|e| match e {
                ValidationError::Storage(e) => e,
                ValidationError::BudgetExceeded => {
                    limits.exceeded("SHACL work", validation.max_work)
                }
                e => Error::Backend {
                    operation: "sandbox SHACL",
                    source: Box::new(e),
                },
            })?;
    limits.charge(shacl_work, shacl_work.saturating_mul(128))?;
    if !violations.is_empty() {
        return Err(Error::ConstraintViolations { violations });
    }
    // Only authorized roots seed demand discovery. The union bounds the
    // evidence to load; each world then evaluates its own actual roots.
    magic::discover(program, goal, &mut inputs, &mut limits).await?;
    let (before, after, terms) = inputs.worlds(&mut limits)?;
    limits.charge(
        before.len().saturating_add(after.len()),
        before.len().saturating_add(after.len()).saturating_mul(64),
    )?;
    let mut leaves = BTreeMap::new();
    let mut trust = shacl_trust;
    for fact in before
        .values()
        .chain(after.values())
        .chain(request.delta.changes.iter().map(|change| &change.fact))
    {
        let tier = fact.handle.trust;
        leaves
            .entry(fact.handle.id)
            .and_modify(|stored: &mut TrustTier| *stored = stored.combine(tier))
            .or_insert(tier);
        trust = trust.combine(tier);
    }
    let (old, old_conflicts) = view(program, goal, before, &terms, at, &mut limits)?;
    let (new, new_conflicts) = view(program, goal, after, &terms, at, &mut limits)?;
    Ok(SandboxEvidence {
        trust,
        leaves,
        outcome: SandboxOutcome {
            added: new.difference(&old).copied().collect(),
            removed: old.difference(&new).copied().collect(),
            conflicts_added: new_conflicts.difference(&old_conflicts).cloned().collect(),
            conflicts_removed: old_conflicts.difference(&new_conflicts).cloned().collect(),
        },
    })
}

fn view(
    program: &Program,
    goal: Demand,
    rows: Rows,
    terms: &BTreeMap<Source, Bytes>,
    at: TimestampNs,
    limits: &mut Limits,
) -> Result<(BTreeSet<Triple>, BTreeSet<ConflictRecord>)> {
    let mut engine = Engine::default();
    let mut roots = Vec::new();
    let mut members = Vec::new();
    for (key, fact) in &rows {
        let change = FactChange {
            kind: ChangeKind::Insert,
            fact: fact.clone(),
        };
        if let Some(terms) = terms.get(key) {
            members.push(RdfMemberChange {
                change,
                terms: terms.clone(),
            });
        } else {
            roots.push(change);
        }
    }
    let stats = engine
        .apply_members(program, &roots, &members, &limits.remaining())
        .map_err(|e| limits.error(e))?;
    limits.account(stats)?;
    let remaining = limits.remaining();
    let mut work = Work::new(&remaining);
    let conflicts = engine
        .diagnostic_view(at, &mut work)
        .map_err(|e| limits.error(e))?
        .into_iter()
        // This request sampled just one nanosecond. A future equality bridge
        // or changed shape in an unsampled slice can end or start a conflict.
        .map(|mut record| {
            record.valid = ReasoningSpan {
                start: at.0,
                end: at.0.checked_add(1),
            };
            record
        })
        .collect();
    limits.account(work.finish())?;
    let mut logical = BTreeSet::new();
    let mut emit = |fact: Triple, limits: &mut Limits| -> Result<()> {
        for t in program.try_rewrite(&fact, || limits.charge(1, size_of::<Triple>() * 2))? {
            logical.insert(t);
        }
        Ok(())
    };
    for row in rows.values() {
        if !engine.source_quarantined(row, at) {
            emit(triple(row), limits)?;
        }
    }
    for (key, span) in engine.inferred() {
        limits.charge(1, 0)?;
        if span.start <= at.0 && span.end.is_none_or(|t| at.0 < t) {
            emit(key, limits)?;
        }
    }
    let conclusions = magic::project(goal, program.same_as(), &logical, limits)?;
    Ok((conclusions, conflicts))
}
