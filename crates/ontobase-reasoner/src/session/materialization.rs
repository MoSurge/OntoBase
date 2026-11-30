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

fn framed(h: &mut blake3::Hasher, bytes: &[u8]) {
    h.update(&(bytes.len() as u64).to_be_bytes());
    h.update(bytes);
}

fn extend_digest(previous: [u8; 32], source: &StatedCommit) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&previous);
    h.update(&source.epoch.0.to_be_bytes());
    h.update(&source.schema.0.to_be_bytes());
    for change in &source.changes {
        let f = &change.fact;
        h.update(&[change.kind as u8, f.handle.kind as u8, f.handle.trust as u8]);
        h.update(&f.handle.tenant.0.to_be_bytes());
        h.update(&f.handle.id.to_be_bytes());
        h.update(&f.subject.to_be_bytes());
        h.update(&f.predicate.to_be_bytes());
        framed(&mut h, f.object.as_bytes());
        h.update(&f.valid.start().0.to_be_bytes());
        h.update(&[u8::from(f.valid.end().is_some())]);
        if let Some(t) = f.valid.end() {
            h.update(&t.0.to_be_bytes());
        }
        framed(&mut h, f.handle.namespace.as_bytes());
        h.update(&(f.handle.policy_tags.len() as u64).to_be_bytes());
        for tag in &*f.handle.policy_tags {
            framed(&mut h, tag.as_bytes());
        }
        h.update(&f.confidence.to_bits().to_be_bytes());
        h.update(&[u8::from(f.props_ref.is_some())]);
        if let Some(p) = f.props_ref {
            h.update(&p.0.to_be_bytes());
        }
    }
    *h.finalize().as_bytes()
}

fn triple(f: &FactRecord) -> Triple {
    Triple {
        subject: f.subject,
        predicate: f.predicate,
        object: f.object,
    }
}

fn limit(epoch: CommitEpoch, resource: &'static str, used: usize, cap: usize) -> Result<()> {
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

// Proof DAGs expose FactIds without a kind discriminator. Reserve explicit
// identities permanently on the branch, including explicit rows later removed.
// Replaying an older checkpoint reconstructs its own independent bindings.
#[derive(Default)]
struct Allocator {
    stated: BTreeSet<FactId>,
    consumed: u64,
}

pub(super) struct Materialization {
    pub engine: Engine,
    pub base: CommitEpoch,
    pub epoch: CommitEpoch,
    digest: [u8; 32],
    allocator: Allocator,
    // Retractions retain a key's ID until an explicit source claims that ID.
    ids: BTreeMap<Triple, FactId>,
    pub keys: BTreeMap<FactId, Triple>,
    spans: BTreeMap<Triple, BTreeSet<Span>>,
}

impl Materialization {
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

    async fn next(
        storage: &dyn StorageBackend,
        branch: &BranchName,
        after: Option<CommitEpoch>,
        target: CommitEpoch,
    ) -> Result<StatedCommit> {
        let source = storage
            .next_stated_commit(branch, after, target)
            .await?
            .ok_or_else(|| {
                invalid(
                    "epoch",
                    "expected a committed source transaction on this branch",
                )
            })?;
        if source.epoch > target || after.is_some_and(|e| source.epoch <= e) {
            return Err(invalid("source journal", "non-monotone commit"));
        }
        if source.changes.iter().any(|c| {
            c.fact.handle.tenant != branch.tenant || c.fact.handle.kind != FactKind::Stated
        }) {
            return Err(Error::PermissionDenied);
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
        let mut explicit = BTreeMap::new();
        let mut allocator = Allocator::default();
        let mut cursor = None;
        let mut digest = program.fingerprint();
        let mut work = 0usize;
        let started = Instant::now();
        loop {
            let src = Self::next(storage, branch, cursor, target).await?;
            work = work.saturating_add(src.changes.len()).saturating_add(1);
            limit(
                src.epoch,
                "bootstrap source candidates",
                work,
                budget.max_candidates,
            )?;
            deadline(src.epoch, started, budget)?;
            digest = extend_digest(digest, &src);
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
            let bytes = explicit
                .len()
                .saturating_mul(size_of::<FactRecord>())
                .saturating_add(allocator.stated.len().saturating_mul(size_of::<FactId>()));
            limit(src.epoch, "bootstrap bytes", bytes, budget.max_bytes)?;
            deadline(src.epoch, started, budget)?;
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
        };
        let stats = mat
            .engine
            .apply(program, &changes, budget)
            .map_err(|e| engine_error(program, target, e))?;
        let net = mat.project(branch.tenant, stats, BTreeMap::new(), budget)?;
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
        self.apply_source(branch, program, budget, &src)
    }

    fn apply_source(
        &mut self,
        branch: &BranchName,
        program: &Program,
        budget: &Budget,
        src: &StatedCommit,
    ) -> Result<Vec<FactChange>> {
        if src.schema != program.schema() {
            return Err(invalid(
                "reasoning program",
                "schema changed; cannot incrementally apply a different program",
            ));
        }
        let stats = self
            .engine
            .apply(program, &src.changes, budget)
            .map_err(|e| engine_error(program, src.epoch, e))?;
        self.digest = extend_digest(self.digest, src);
        self.epoch = src.epoch;
        let mut displaced = BTreeMap::new();
        for change in &src.changes {
            let id = change.fact.handle.id;
            if self.allocator.stated.insert(id)
                && let Some(key) = self.keys.remove(&id)
            {
                self.ids.remove(&key);
                displaced.insert(key, id);
            }
        }
        self.project(branch.tenant, stats, displaced, budget)
    }

    pub async fn recover(
        storage: &dyn StorageBackend,
        branch: &BranchName,
        program: &Program,
        budget: &Budget,
        cp: &EntailedCheckpoint,
    ) -> Result<Self> {
        if cp.rules != program.fingerprint() || cp.schema != program.schema() {
            return Err(invalid("reasoning program", "stored program differs"));
        }
        let start = Instant::now();
        let mut records = 0usize;
        let (mut state, _) = Self::bootstrap(storage, branch, program, budget, first(cp)?).await?;
        while state.epoch < cp.epoch {
            let src = Self::next(storage, branch, Some(state.epoch), cp.epoch).await?;
            records = records.saturating_add(src.changes.len()).saturating_add(1);
            limit(
                src.epoch,
                "recovery source candidates",
                records,
                budget.max_candidates,
            )?;
            deadline(src.epoch, start, budget)?;
            state.apply_source(branch, program, budget, &src)?;
        }
        deadline(cp.epoch, start, budget)?;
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
            h.update(b"OntoBase inferred identity v1");
            h.update(&self.digest);
            h.update(&key.subject.to_be_bytes());
            h.update(&key.predicate.to_be_bytes());
            framed(&mut h, key.object.as_bytes());
            h.update(&id.to_be_bytes());
            self.digest = *h.finalize().as_bytes();
            return Ok(id);
        }
    }

    fn project(
        &mut self,
        tenant: TenantId,
        mut stats: Stats,
        displaced: BTreeMap<Triple, FactId>,
        budget: &Budget,
    ) -> Result<Vec<FactChange>> {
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
            deadline(self.epoch, start, budget)?;
            let new: BTreeSet<_> = self.engine.inferred_for(&key).into_iter().collect();
            let old = self.spans.remove(&key).unwrap_or_default();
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
                    removals.push(projected(tenant, id, key, *span, ChangeKind::Retract)?);
                }
            }
            if !new.is_empty() {
                let id = match self.ids.get(&key) {
                    Some(id) => *id,
                    None => self.allocate(tenant, key, &mut probes, budget)?,
                };
                for span in new.iter().filter(|s| moved || !old.contains(s)) {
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
        deadline(self.epoch, start, budget)?;
        removals.append(&mut additions);
        Ok(removals)
    }
    pub fn id(&self, key: &Triple) -> Option<FactId> {
        self.ids.get(key).copied()
    }
}

fn projected(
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
