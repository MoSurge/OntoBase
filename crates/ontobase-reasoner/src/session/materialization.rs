use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

use super::{backend, engine_error, invalid};
use crate::{
    engine::{Budget, Engine, Span, Stats},
    program::{Program, Triple},
};
use ontobase_traits::*;

// The durable source journal is the recovery log. The checkpoint commits to
// its exact contents, the first materialised epoch and the projection allocator.
// Recovery regenerates indices and finite witnesses independently of the process.
const VERSION: u8 = 1;
const ID_SPACE: u64 = 1 << 40;
pub(super) fn first(cp: &EntailedCheckpoint) -> Result<CommitEpoch> {
    let b = &cp.recovery;
    if b.len() != 49 || b[0] != VERSION {
        return Err(invalid("recovery", "invalid checkpoint format"));
    }
    let epoch = CommitEpoch(u64::from_be_bytes(
        b[1..9]
            .try_into()
            .map_err(|_| invalid("recovery", "first epoch"))?,
    ));
    if epoch > cp.epoch {
        return Err(invalid("recovery", "base follows checkpoint"));
    }
    Ok(epoch)
}

fn extend_digest(previous: [u8; 32], source: &RdfStatedCommit) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    source.visit_recovery(&previous, |part| {
        h.update(part);
    });
    *h.finalize().as_bytes()
}

fn triple(f: &FactRecord) -> Triple {
    Triple {
        subject: f.subject,
        predicate: f.predicate,
        object: f.object,
    }
}

pub(super) fn limit(
    epoch: CommitEpoch,
    resource: &'static str,
    used: usize,
    cap: usize,
) -> Result<()> {
    if used > cap {
        return Err(Error::ReasoningBudget {
            epoch,
            stratum: None,
            rule: None,
            resource,
            used,
            limit: cap,
        });
    }
    Ok(())
}

fn deadline(epoch: CommitEpoch, start: Instant, budget: &Budget) -> Result<()> {
    let nanos = |d: std::time::Duration| d.as_nanos().min(usize::MAX as u128) as usize;
    limit(
        epoch,
        "replay or projection time (ns)",
        nanos(start.elapsed()),
        nanos(budget.timeout),
    )
}

/// Publication has a per-batch budget. A query owns its complete replay and
/// debits all batches, including bootstrap and projected identity bookkeeping.
pub(super) enum Replay {
    Batch(Budget),
    Query { left: Budget, started: Instant },
}

impl Replay {
    pub(super) fn query(budget: Budget, started: Instant) -> Self {
        Self::Query {
            left: budget,
            started,
        }
    }

    pub(super) fn remaining(&self) -> Result<Budget> {
        match self {
            Self::Batch(b) => Ok(*b),
            Self::Query { left, started } => {
                let timeout = left
                    .timeout
                    .checked_sub(started.elapsed())
                    .filter(|d| !d.is_zero())
                    .ok_or(Error::Timeout {
                        operation: "query entailment replay",
                        timeout: left.timeout,
                    })?;
                Ok(Budget { timeout, ..*left })
            }
        }
    }

    pub(super) fn debit(
        &mut self,
        epoch: CommitEpoch,
        visits: usize,
        derived: usize,
        bytes: usize,
    ) -> Result<()> {
        if let Self::Query { left, .. } = self {
            limit(
                epoch,
                "query replay candidates",
                visits,
                left.max_candidates,
            )?;
            limit(epoch, "query replay derivations", derived, left.max_derived)?;
            limit(epoch, "query replay bytes", bytes, left.max_bytes)?;
            left.max_candidates -= visits;
            left.max_derived -= derived;
            left.max_bytes -= bytes;
            self.remaining()?;
        }
        Ok(())
    }

    fn source(&mut self, branch: &BranchName, record: &RdfStatedCommit) -> Result<()> {
        let src = &record.native;
        let changes = || {
            src.changes
                .iter()
                .chain(record.members.iter().map(|m| &m.change))
        };
        if matches!(self, Self::Query { .. }) {
            // Charge the journal record, retained indexed copies and policy
            // metadata before incorporating this transaction into the draft.
            self.debit(
                src.epoch,
                1usize
                    .saturating_add(src.changes.len())
                    .saturating_add(record.members.len()),
                0,
                src.changes
                    .capacity()
                    .saturating_mul(size_of::<FactChange>() + 128)
                    .saturating_add(
                        record
                            .members
                            .capacity()
                            .saturating_mul(size_of::<RdfMemberChange>() + 128),
                    ),
            )?;
            for member in &record.members {
                self.debit(src.epoch, 0, 0, member.terms.len())?;
            }
            for change in changes() {
                let h = &change.fact.handle;
                self.debit(src.epoch, h.policy_tags.len(), 0, h.namespace.len())?;
                for tag in &*h.policy_tags {
                    self.debit(
                        src.epoch,
                        0,
                        0,
                        tag.len().saturating_add(size_of::<std::sync::Arc<str>>()),
                    )?;
                }
            }
        }
        if changes().any(|c| {
            c.fact.handle.tenant != branch.tenant || c.fact.handle.kind != FactKind::Stated
        }) {
            return Err(Error::PermissionDenied);
        }
        Ok(())
    }
}

// Proof DAGs expose FactIds without a kind discriminator. Reserve explicit
// identities permanently on the branch, including explicit rows later removed.
// Replaying an older checkpoint reconstructs its own independent bindings.
#[derive(Clone, Default)]
struct Allocator {
    stated: BTreeSet<FactId>,
    consumed: u64,
}

#[derive(Clone)]
pub(super) struct Materialization {
    pub engine: Engine,
    pub base: CommitEpoch,
    pub epoch: CommitEpoch,
    digest: [u8; 32],
    allocator: Allocator,
    // Retractions retain a key's ID until an explicit source claims that ID.
    ids: BTreeMap<Triple, FactId>,
    pub keys: BTreeMap<FactId, Triple>,
    pub(super) spans: BTreeMap<Triple, BTreeSet<Span>>,
    pub(super) predicates: crate::engine::PredicateRows<Triple>,
}

impl Materialization {
    /// No journal or shared cache is read. Transient head IDs are allocated
    /// only against this caller's roots and are local to the pinned view.
    pub(super) fn authorized(
        program: &Program,
        ctx: &AuthContext,
        record: &RdfStatedCommit,
        replay: &mut Replay,
    ) -> Result<Self> {
        let epoch = ctx.snapshot.commit;
        replay.source(&ctx.snapshot.branch, record)?;
        replay.debit(epoch, 0, 0, size_of::<Self>())?;
        for rule in program.rules() {
            let bytes = size_of::<(String, RuleWeight, crate::semiring::Scores, usize)>();
            replay.debit(epoch, 1, 0, bytes.saturating_add(rule.id.len()))?;
        }
        let mut allocator = Allocator::default();
        for root in record
            .native
            .changes
            .iter()
            .chain(record.members.iter().map(|m| &m.change))
        {
            if ctx
                .snapshot
                .valid_at
                .is_some_and(|at| !root.fact.valid.contains(at))
            {
                return Err(Error::PermissionDenied);
            }
            allocator.stated.insert(root.fact.handle.id);
        }
        let mut state = Self {
            engine: Engine::default(),
            base: epoch,
            epoch,
            digest: program.fingerprint(),
            allocator,
            ids: BTreeMap::new(),
            keys: BTreeMap::new(),
            spans: BTreeMap::new(),
            predicates: Default::default(),
        };
        let stats = state
            .engine
            .load_snapshot(
                program,
                &record.native.changes,
                &record.members,
                &replay.remaining()?,
            )
            .map_err(|e| engine_error(program, epoch, e))?;
        state.project(ctx.snapshot.branch.tenant, stats, BTreeMap::new(), replay)?;
        Ok(state)
    }
    pub fn checkpoint(&self, program: &Program) -> EntailedCheckpoint {
        let mut recovery = vec![VERSION];
        recovery.extend(self.base.0.to_be_bytes());
        recovery.extend(self.allocator.consumed.to_be_bytes());
        recovery.extend(self.digest);
        EntailedCheckpoint {
            epoch: self.epoch,
            schema: program.schema(),
            rules: program.fingerprint(),
            recovery: recovery.into(),
        }
    }

    pub(super) async fn next(
        storage: &dyn StorageBackend,
        branch: &BranchName,
        after: Option<CommitEpoch>,
        target: CommitEpoch,
    ) -> Result<RdfStatedCommit> {
        let source = match storage.next_rdf_stated_commit(branch, after, target).await {
            Ok(source) => source,
            // v0.2 plugins supply native changes. Member-capable backends must
            // refuse the v0.2 journal read whenever it would omit a member.
            Err(Error::Unsupported {
                operation: "RDF source journal",
            }) => storage
                .next_stated_commit(branch, after, target)
                .await?
                .map(|native| RdfStatedCommit {
                    native,
                    members: Vec::new(),
                }),
            Err(error) => return Err(error),
        }
        .ok_or_else(|| {
            invalid(
                "epoch",
                "expected a committed source transaction on this branch",
            )
        })?;
        if source.native.epoch > target || after.is_some_and(|e| source.native.epoch <= e) {
            return Err(invalid("source journal", "non-monotone commit"));
        }
        Ok(source)
    }

    /// A new session may start at the first requested schema snapshot. Previous
    /// schema epochs contribute only explicit input to that initial evaluation.
    pub async fn bootstrap(
        storage: &dyn StorageBackend,
        branch: &BranchName,
        program: &Program,
        budget: &Budget,
        target: CommitEpoch,
    ) -> Result<(Self, Vec<FactChange>)> {
        Self::bootstrap_in(
            storage,
            branch,
            program,
            &mut Replay::Batch(*budget),
            target,
        )
        .await
    }

    async fn bootstrap_in(
        storage: &dyn StorageBackend,
        branch: &BranchName,
        program: &Program,
        replay: &mut Replay,
        target: CommitEpoch,
    ) -> Result<(Self, Vec<FactChange>)> {
        let budget = replay.remaining()?;
        if matches!(replay, Replay::Query { .. }) {
            // Initial Engine::apply builds request-owned rule names, weights,
            // score factors and strata even for an empty source snapshot.
            replay.debit(target, 0, 0, size_of::<Self>())?;
            for r in program.rules() {
                let bytes = size_of::<(String, RuleWeight, crate::semiring::Scores, usize)>();
                replay.debit(target, 1, 0, bytes.saturating_add(r.id.len()))?;
            }
        }
        let mut explicit = BTreeMap::new();
        let mut members = BTreeMap::new();
        let mut member_bytes = 0usize;
        let mut allocator = Allocator::default();
        let mut cursor = None;
        let mut digest = program.fingerprint();
        let mut work = 0usize;
        let started = Instant::now();
        loop {
            let record = Self::next(storage, branch, cursor, target).await?;
            replay.source(branch, &record)?;
            digest = extend_digest(digest, &record);
            let src = record.native;
            work = work
                .saturating_add(src.changes.len())
                .saturating_add(record.members.len())
                .saturating_add(1);
            limit(
                src.epoch,
                "bootstrap source candidates",
                work,
                budget.max_candidates,
            )?;
            deadline(src.epoch, started, &budget)?;
            for c in src.changes {
                allocator.stated.insert(c.fact.handle.id);
                let slot = (triple(&c.fact), c.fact.valid.start());
                match c.kind {
                    ChangeKind::Insert => {
                        explicit.insert(slot, c.fact);
                    }
                    ChangeKind::Retract => {
                        explicit.remove(&slot);
                    }
                }
            }
            for member in record.members {
                let row = &member.change.fact;
                allocator.stated.insert(row.handle.id);
                let key = crate::engine::Source::from(row);
                if let Some(old) = members.remove(&key) {
                    let old: RdfMemberChange = old;
                    if old.terms != member.terms {
                        return Err(invalid("RDF journal", "member terms changed"));
                    }
                    member_bytes -= old.terms.len();
                }
                if member.change.kind == ChangeKind::Insert {
                    member_bytes = member_bytes
                        .checked_add(member.terms.len())
                        .ok_or_else(|| invalid("RDF journal", "member size overflow"))?;
                    members.insert(key, member);
                }
            }
            let bytes = explicit
                .len()
                .saturating_mul(size_of::<FactRecord>())
                .saturating_add(allocator.stated.len().saturating_mul(size_of::<FactId>()))
                .saturating_add(
                    members
                        .len()
                        .saturating_mul(size_of::<RdfMemberChange>() + 128),
                )
                .saturating_add(member_bytes);
            limit(src.epoch, "bootstrap bytes", bytes, budget.max_bytes)?;
            deadline(src.epoch, started, &budget)?;
            cursor = Some(src.epoch);
            if src.epoch == target {
                if src.schema != program.schema() {
                    return Err(invalid(
                        "reasoning program",
                        "source schema differs from compiled schema",
                    ));
                }
                break;
            }
        }
        let changes = explicit
            .into_values()
            .map(|fact| FactChange {
                kind: ChangeKind::Insert,
                fact,
            })
            .collect::<Vec<_>>();
        let mut mat = Self {
            engine: Engine::default(),
            base: target,
            epoch: target,
            digest,
            allocator,
            ids: BTreeMap::new(),
            keys: BTreeMap::new(),
            spans: BTreeMap::new(),
            predicates: Default::default(),
        };
        let stats = mat
            .engine
            .apply_members(
                program,
                &changes,
                &members.into_values().collect::<Vec<_>>(),
                &replay.remaining()?,
            )
            .map_err(|e| engine_error(program, target, e))?;
        let net = mat.project(branch.tenant, stats, BTreeMap::new(), replay)?;
        Ok((mat, net))
    }

    pub async fn step(
        &mut self,
        storage: &dyn StorageBackend,
        branch: &BranchName,
        program: &Program,
        budget: &Budget,
        target: CommitEpoch,
    ) -> Result<Vec<FactChange>> {
        let src = Self::next(storage, branch, Some(self.epoch), target).await?;
        self.apply_source(branch, program, &mut Replay::Batch(*budget), &src)
    }

    pub(super) fn apply_source(
        &mut self,
        branch: &BranchName,
        program: &Program,
        replay: &mut Replay,
        record: &RdfStatedCommit,
    ) -> Result<Vec<FactChange>> {
        let src = &record.native;
        if src.schema != program.schema() {
            return Err(invalid(
                "reasoning program",
                "schema changed; cannot incrementally apply a different program",
            ));
        }
        replay.source(branch, record)?;
        let stats = self
            .engine
            .apply_members(program, &src.changes, &record.members, &replay.remaining()?)
            .map_err(|e| engine_error(program, src.epoch, e))?;
        self.digest = extend_digest(self.digest, record);
        self.epoch = src.epoch;
        let mut displaced = BTreeMap::new();
        for change in src
            .changes
            .iter()
            .chain(record.members.iter().map(|m| &m.change))
        {
            let id = change.fact.handle.id;
            if self.allocator.stated.insert(id)
                && let Some(key) = self.keys.remove(&id)
            {
                self.ids.remove(&key);
                displaced.insert(key, id);
            }
        }
        self.project(branch.tenant, stats, displaced, replay)
    }

    pub async fn recover(
        storage: &dyn StorageBackend,
        branch: &BranchName,
        program: &Program,
        budget: &Budget,
        cp: &EntailedCheckpoint,
    ) -> Result<Self> {
        Self::recover_in(storage, branch, program, &mut Replay::Batch(*budget), cp).await
    }

    pub(super) async fn recover_in(
        storage: &dyn StorageBackend,
        branch: &BranchName,
        program: &Program,
        replay: &mut Replay,
        cp: &EntailedCheckpoint,
    ) -> Result<Self> {
        if cp.rules != program.fingerprint() || cp.schema != program.schema() {
            return Err(invalid("reasoning program", "stored program differs"));
        }
        let start = Instant::now();
        let budget = replay.remaining()?;
        let mut records = 0usize;
        let (mut state, _) =
            Self::bootstrap_in(storage, branch, program, replay, first(cp)?).await?;
        while state.epoch < cp.epoch {
            let src = Self::next(storage, branch, Some(state.epoch), cp.epoch).await?;
            records = records
                .saturating_add(src.native.changes.len())
                .saturating_add(src.members.len())
                .saturating_add(1);
            limit(
                src.native.epoch,
                "recovery source candidates",
                records,
                budget.max_candidates,
            )?;
            deadline(src.native.epoch, start, &budget)?;
            state.apply_source(branch, program, replay, &src)?;
        }
        deadline(cp.epoch, start, &budget)?;
        if state.checkpoint(program) != *cp {
            return Err(invalid(
                "recovery",
                "journal or derived identity allocator disagrees with checkpoint",
            ));
        }
        Ok(state)
    }

    fn identity_bytes(&self, extra: usize) -> usize {
        self.ids
            .len()
            .saturating_add(extra)
            .saturating_mul(2 * size_of::<(Triple, FactId)>())
            .saturating_add(
                self.allocator
                    .stated
                    .len()
                    .saturating_mul(size_of::<FactId>()),
            )
    }

    fn allocate(
        &mut self,
        tenant: TenantId,
        key: Triple,
        probes: &mut usize,
        budget: &Budget,
    ) -> Result<FactId> {
        limit(
            self.epoch,
            "identity index bytes",
            self.identity_bytes(1),
            budget.max_bytes,
        )?;
        loop {
            *probes = probes.saturating_add(1);
            limit(
                self.epoch,
                "identity probes",
                *probes,
                budget.max_candidates,
            )?;
            let sequence = (ID_SPACE - 1)
                .checked_sub(self.allocator.consumed)
                .ok_or_else(|| invalid("projection identity", "inferred ID space exhausted"))?;
            self.allocator.consumed += 1;
            let id = FactId::new(tenant.0, sequence)
                .map_err(|e| backend("allocate inferred identity", e))?;
            if self.allocator.stated.contains(&id) {
                continue;
            }
            self.ids.insert(key, id);
            self.keys.insert(id, key);
            let mut h = blake3::Hasher::new();
            visit_inferred_allocation_v1(
                &self.digest,
                key.subject,
                key.predicate,
                key.object,
                id,
                |part| {
                    h.update(part);
                },
            );
            self.digest = *h.finalize().as_bytes();
            return Ok(id);
        }
    }

    fn project(
        &mut self,
        tenant: TenantId,
        mut stats: Stats,
        displaced: BTreeMap<Triple, FactId>,
        replay: &mut Replay,
    ) -> Result<Vec<FactChange>> {
        replay.debit(self.epoch, stats.candidates, stats.derived, stats.bytes)?;
        let budget = replay.remaining()?;
        let start = Instant::now();
        let mut removals = Vec::new();
        let mut additions = Vec::new();
        let mut probes = 0;
        stats.touched.extend(displaced.keys().copied());
        limit(
            self.epoch,
            "identity index bytes",
            self.identity_bytes(0),
            budget.max_bytes,
        )?;
        for key in stats.touched {
            deadline(self.epoch, start, &budget)?;
            replay.debit(self.epoch, 1, 0, 0)?;
            let mut new = BTreeSet::new();
            for span in self.engine.inferred_spans(&key) {
                replay.debit(self.epoch, 1, 0, size_of::<Span>() + 48)?;
                new.insert(span);
            }
            let old = self.spans.remove(&key).unwrap_or_default();
            if old.is_empty() && !new.is_empty() {
                replay.debit(self.epoch, 0, 0, size_of::<Triple>() + 128)?;
                self.predicates.insert(key, key);
            } else if !old.is_empty() && new.is_empty() {
                self.predicates.remove(key, &key);
            }
            let previous_id = displaced.get(&key).or_else(|| self.ids.get(&key)).copied();
            let moved = displaced.contains_key(&key);
            if !old.is_empty() {
                let id = previous_id.ok_or_else(|| {
                    invalid(
                        "projection identity",
                        "active interval has no prior identity",
                    )
                })?;
                for span in old.iter().filter(|s| moved || !new.contains(s)) {
                    replay.debit(self.epoch, 1, 0, 2 * size_of::<FactChange>())?;
                    removals.push(projected(tenant, id, key, *span, ChangeKind::Retract)?);
                }
            }
            if !new.is_empty() {
                let id = match self.ids.get(&key) {
                    Some(id) => *id,
                    None => self.allocate(tenant, key, &mut probes, &budget)?,
                };
                for span in new.iter().filter(|s| moved || !old.contains(s)) {
                    replay.debit(self.epoch, 1, 0, 2 * size_of::<FactChange>())?;
                    additions.push(projected(tenant, id, key, *span, ChangeKind::Insert)?);
                }
                self.spans.insert(key, new);
            }
            let n = removals.len().saturating_add(additions.len());
            limit(self.epoch, "projected rows", n, budget.max_candidates)?;
            limit(
                self.epoch,
                "projection bytes",
                n.saturating_mul(size_of::<FactChange>())
                    .saturating_add(self.identity_bytes(0)),
                budget.max_bytes,
            )?;
        }
        replay.debit(self.epoch, probes, 0, 0)?;
        deadline(self.epoch, start, &budget)?;
        removals.append(&mut additions);
        Ok(removals)
    }
    pub fn id(&self, key: &Triple) -> Option<FactId> {
        self.ids.get(key).copied()
    }
}

pub(super) fn projected(
    tenant: TenantId,
    id: FactId,
    key: Triple,
    span: Span,
    kind: ChangeKind,
) -> Result<FactChange> {
    Ok(FactChange {
        kind,
        fact: FactRecord {
            handle: FactHandle {
                id,
                tenant,
                kind: FactKind::Inferred,
                namespace: "_sys_inferred".into(),
                trust: TrustTier::ExternalUntrusted,
                policy_tags: Default::default(),
            },
            subject: key.subject,
            predicate: key.predicate,
            object: key.object,
            valid: ValidInterval::new(TimestampNs(span.start), span.end.map(TimestampNs))?,
            confidence: Confidence::from_bits(0x3c00)?,
            props_ref: None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    mod rdf_recovery;
    use crate::program::{Atom, Rule, Term};
    use futures_executor::block_on;
    use ontobase_id::EntityId;
    use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
    use ontobase_storage_local::LocalStorage;

    fn rule_program() -> Program {
        let mut schema = OntologyDefinition::new(0, 99);
        for p in [1, 2] {
            schema.tbox.predicates.insert(
                p,
                Property {
                    name: format!("role{p}"),
                    datatype: Datatype::Node,
                    domain: None,
                    range: None,
                },
            );
        }
        let atom = |p| Atom {
            subject: Term::Var(0),
            predicate: PredId::new(p),
            object: Term::Var(1),
        };
        let rules = vec![Rule {
            id: "copy".into(),
            head: atom(2),
            body: vec![atom(1)],
        }];
        Program::compile(
            &schema.compile(Default::default()).unwrap(),
            rules,
            Default::default(),
        )
        .unwrap()
    }
    async fn insert(
        store: &LocalStorage,
        branch: &BranchName,
        id: FactId,
        parent: bool,
    ) -> CommitEpoch {
        let node = NodeId::Entity(EntityId::new(1, 7).unwrap());
        let mut row = projected(
            branch.tenant,
            id,
            Triple {
                subject: node,
                predicate: PredId::new(if parent { 2 } else { 1 }),
                object: EncodedValue::node(node),
            },
            Span {
                start: 0,
                end: None,
            },
            ChangeKind::Insert,
        )
        .unwrap();
        row.fact.handle.kind = FactKind::Stated;
        store
            .apply_batch(
                WriteBatch {
                    changes: vec![row],
                    ..Default::default()
                },
                WriteOptions {
                    branch: branch.clone(),
                    expected_head: None,
                },
            )
            .await
            .unwrap()
    }

    #[test]
    fn explicit_ids_displace_inference_atomically_and_replay_preserves_historical_ids() {
        block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let store = LocalStorage::open(dir.path(), []).unwrap();
            let branch = store.ensure_main(TenantId(1)).unwrap();
            let program = rule_program();
            let budget = Budget::default();
            // A user-provided ID at the top of the 40-bit space precedes the first allocation.
            let explicit = FactId::new(1, ID_SPACE - 1).unwrap();
            let first = insert(&store, &branch, explicit, false).await;
            let (mut state, delta) =
                Materialization::bootstrap(&store, &branch, &program, &budget, first)
                    .await
                    .unwrap();
            assert_eq!(delta.len(), 1);
            let old = delta[0].fact.handle.id;
            let key = triple(&delta[0].fact);
            assert_eq!(old.sequence(), ID_SPACE - 2);
            let before = state.checkpoint(&program);
            store
                .publish_entailed(&branch, None, before.clone(), delta)
                .await
                .unwrap();

            // The inferred relation stays true throughout this source epoch. Only identity changes.
            let second = insert(&store, &branch, old, true).await;
            let delta = state
                .step(&store, &branch, &program, &budget, second)
                .await
                .unwrap();
            assert_eq!(delta.len(), 2);
            assert_eq!(
                (delta[0].kind, delta[0].fact.handle.id),
                (ChangeKind::Retract, old)
            );
            let new = delta[1].fact.handle.id;
            assert_eq!(
                (delta[1].kind, new.sequence()),
                (ChangeKind::Insert, ID_SPACE - 3)
            );
            let latest = state.checkpoint(&program);
            store
                .publish_entailed(&branch, Some(first), latest.clone(), delta)
                .await
                .unwrap();

            for (checkpoint, id) in [(&before, old), (&latest, new)] {
                let view = SnapshotView {
                    branch: branch.clone(),
                    commit: checkpoint.epoch,
                    valid_at: Some(TimestampNs(0)),
                };
                let rows = store.inferred_facts(view).await.unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].handle.id, id);
                let reopened =
                    Materialization::recover(&store, &branch, &program, &budget, checkpoint)
                        .await
                        .unwrap();
                assert_eq!(reopened.id(&key), Some(id));
                let proof = reopened
                    .engine
                    .authorize(key, TimestampNs(0), |_| true, &budget)
                    .unwrap()
                    .unwrap();
                assert_eq!(proof.leaves[0].id, explicit);
                assert!(!reopened.keys.contains_key(&explicit));
                if id == new {
                    assert!(!reopened.keys.contains_key(&old));
                }
            }
            let mut corrupted = latest;
            let mut bytes = corrupted.recovery.to_vec();
            bytes[16] ^= 1; // low byte of the allocation cursor
            corrupted.recovery = bytes.into();
            assert!(matches!(
                Materialization::recover(&store, &branch, &program, &budget, &corrupted).await,
                Err(Error::InvalidInput {
                    field: "recovery",
                    ..
                })
            ));
        });
    }
}
