//! A single tenant, branch and compiled rule set, with a durable source cursor.
mod materialization;
use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    dispatch::{Watermarks, Worker},
    engine::{Budget, EngineError, Premise, Proof},
    program::{Program, Rule, Triple},
};
use futures_executor::block_on;
use futures_util::future::{Either, select};
use materialization::{Materialization, first};
use ontobase_metamodel::{HierarchyBudget, OntologyDefinition};
use ontobase_traits::*;

fn invalid(field: &'static str, reason: &str) -> Error {
    Error::InvalidInput {
        field,
        reason: reason.into(),
    }
}
fn backend(operation: &'static str, e: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::Backend {
        operation,
        source: Box::new(e),
    }
}

fn engine_error(program: &Program, epoch: CommitEpoch, error: EngineError) -> Error {
    match error {
        EngineError::Budget {
            resource,
            limit,
            used,
            stratum,
            rule,
        } => Error::ReasoningBudget {
            epoch,
            stratum,
            rule: rule
                .and_then(|i| program.rules().get(i))
                .map(|r| r.id.clone()),
            resource,
            used,
            limit,
        },
        e => backend("evaluate rule program", e),
    }
}

struct Core {
    storage: Arc<dyn StorageBackend>,
    catalog: Arc<dyn CatalogControlPlane>,
    branch: BranchName,
    program: Arc<Program>,
    budget: Budget,
    cache: Option<Materialization>,
    water: Watermarks,
    suspended: Option<Limit>,
}

// A deterministic failing batch must not restart its SCC on every duplicate
// notification. A session with a larger budget can resume from the last commit.
struct Limit {
    epoch: CommitEpoch,
    stratum: Option<usize>,
    rule: Option<String>,
    resource: &'static str,
    used: usize,
    limit: usize,
}

impl Limit {
    fn error(&self) -> Error {
        Error::ReasoningBudget {
            epoch: self.epoch,
            stratum: self.stratum,
            rule: self.rule.clone(),
            resource: self.resource,
            used: self.used,
            limit: self.limit,
        }
    }
}

impl Core {
    async fn pinned(&self, requested: CommitEpoch) -> Result<CommitEpoch> {
        let snap = self
            .catalog
            .read_manifest(&self.branch, Some(requested))
            .await?;
        if snap.branch != self.branch
            || snap.schema != self.program.schema()
            || snap.commit > requested
        {
            return Err(invalid(
                "reasoning program",
                "manifest does not belong to this branch and schema",
            ));
        }
        Ok(snap.commit)
    }
    async fn at(&mut self, requested: CommitEpoch) -> Result<&Materialization> {
        let epoch = self.pinned(requested).await?;
        let cp = self
            .storage
            .entailed_checkpoint(&self.branch, Some(epoch))
            .await?;
        let available = cp.as_ref().map(|c| c.epoch);
        let cp = cp.filter(|c| c.epoch == epoch).ok_or(Error::NotEntailed {
            requested: epoch,
            available,
        })?;
        if cp.rules != self.program.fingerprint() || cp.schema != self.program.schema() {
            return Err(invalid("reasoning program", "incompatible checkpoint"));
        }
        if !self.cache.as_ref().is_some_and(|s| s.epoch == epoch) {
            self.cache = Some(
                Materialization::recover(
                    &*self.storage,
                    &self.branch,
                    &self.program,
                    &self.budget,
                    &cp,
                )
                .await?,
            );
        }
        self.cache
            .as_ref()
            .ok_or_else(|| invalid("recovery", "missing complete materialisation"))
    }
    async fn advance(&mut self, target: CommitEpoch) -> Result<()> {
        if self.pinned(target).await? != target {
            return Err(invalid(
                "epoch",
                "notification does not identify a branch source commit",
            ));
        }
        let cp = self.storage.entailed_checkpoint(&self.branch, None).await?;
        if let Some(limit) = &self.suspended {
            if cp.as_ref().is_some_and(|cp| cp.epoch >= limit.epoch) {
                self.suspended = None;
            } else if target >= limit.epoch {
                return Err(limit.error());
            }
        }
        let result = self.advance_from(target, cp).await;
        if let Err(Error::ReasoningBudget {
            epoch,
            stratum,
            rule,
            resource,
            used,
            limit,
        }) = &result
        {
            self.suspended = Some(Limit {
                epoch: *epoch,
                stratum: *stratum,
                rule: rule.clone(),
                resource,
                used: *used,
                limit: *limit,
            });
        }
        result
    }

    async fn advance_from(
        &mut self,
        target: CommitEpoch,
        cp: Option<EntailedCheckpoint>,
    ) -> Result<()> {
        let mut state = if let Some(cp) = cp {
            if cp.rules != self.program.fingerprint() || cp.schema != self.program.schema() {
                return Err(invalid(
                    "reasoning program",
                    "cross-program incremental publication rejected",
                ));
            }
            let base = first(&cp)?;
            if target < base {
                return Err(Error::NotEntailed {
                    requested: target,
                    available: Some(cp.epoch),
                });
            }
            if cp.epoch >= target {
                self.water.published(base, cp.epoch);
                return Ok(());
            }
            match self.cache.take() {
                Some(state) if state.epoch == cp.epoch => state,
                _ => {
                    Materialization::recover(
                        &*self.storage,
                        &self.branch,
                        &self.program,
                        &self.budget,
                        &cp,
                    )
                    .await?
                }
            }
        } else {
            // Entail each source commit of the schema in order, including empty
            // commits. The first one can inherit Stated rows from older schemas.
            let mut previous = None;
            let started = Instant::now();
            let mut reads = 0usize;
            let base = loop {
                let src = self
                    .storage
                    .next_stated_commit(&self.branch, previous, target)
                    .await?
                    .ok_or_else(|| invalid("source journal", "schema has no source snapshot"))?;
                if previous.is_some_and(|e| src.epoch <= e) || src.epoch > target {
                    return Err(invalid("source journal", "out-of-order commit"));
                }
                if src.schema == self.program.schema() {
                    break src.epoch;
                }
                reads += 1;
                if reads > self.budget.max_candidates {
                    return Err(Error::ReasoningBudget {
                        epoch: src.epoch,
                        stratum: None,
                        rule: None,
                        resource: "bootstrap commits",
                        used: reads,
                        limit: self.budget.max_candidates,
                    });
                }
                if started.elapsed() >= self.budget.timeout {
                    return Err(Error::ReasoningBudget {
                        epoch: src.epoch,
                        stratum: None,
                        rule: None,
                        resource: "bootstrap time (ms)",
                        used: started.elapsed().as_millis().min(usize::MAX as u128) as usize,
                        limit: self.budget.timeout.as_millis().min(usize::MAX as u128) as usize,
                    });
                }
                previous = Some(src.epoch);
            };
            let (state, net) = Materialization::bootstrap(
                &*self.storage,
                &self.branch,
                &self.program,
                &self.budget,
                base,
            )
            .await?;
            self.storage
                .publish_entailed(&self.branch, None, state.checkpoint(&self.program), net)
                .await?;
            self.water.published(base, base);
            state
        };
        while state.epoch < target {
            let expected = state.epoch;
            let net = state
                .step(
                    &*self.storage,
                    &self.branch,
                    &self.program,
                    &self.budget,
                    target,
                )
                .await?;
            self.storage
                .publish_entailed(
                    &self.branch,
                    Some(expected),
                    state.checkpoint(&self.program),
                    net,
                )
                .await?;
            self.water.published(state.base, state.epoch);
        }
        self.cache = Some(state);
        Ok(())
    }
}

pub struct ReasoningSession {
    branch: BranchName,
    program: Arc<Program>,
    storage: Arc<dyn StorageBackend>,
    worker: Worker<Core>,
    water: Watermarks,
}

impl ReasoningSession {
    /// Bind to the ontology in a real catalog snapshot. Custom rules are part
    /// of the persisted program fingerprint, even at the same schema epoch.
    pub async fn open(
        storage: Arc<dyn StorageBackend>,
        catalog: Arc<dyn CatalogControlPlane>,
        branch: BranchName,
        at: Option<CommitEpoch>,
        extra: Vec<Rule>,
        compile_budget: HierarchyBudget,
        budget: Budget,
    ) -> Result<Self> {
        let snap = catalog.read_manifest(&branch, at).await?;
        if snap.branch != branch || at.is_some_and(|e| snap.commit > e) {
            return Err(invalid("manifest", "catalog returned a different scope"));
        }
        let raw = catalog.read_ontology(branch.tenant, snap.schema).await?;
        let definition = match raw {
            Some(bytes) => OntologyDefinition::from_bytes(&bytes)
                .map_err(|e| backend("decode reasoning ontology", e))?,
            None if snap.schema == SchemaEpoch(0) => OntologyDefinition::default(),
            None => {
                return Err(Error::Unsupported {
                    operation: "reasoning over a schema without its ontology",
                });
            }
        };
        if definition.epoch != snap.schema.0 {
            return Err(invalid("schema", "ontology epoch differs from manifest"));
        }
        let compiled = definition
            .compile(compile_budget)
            .map_err(|e| backend("compile ontology", e))?;
        let program = Arc::new(
            Program::compile(&compiled, extra, compile_budget)
                .map_err(|e| backend("compile rule program", e))?,
        );
        let cp = storage.entailed_checkpoint(&branch, None).await?;
        let initial = match cp {
            Some(cp) if cp.schema == program.schema() && cp.rules == program.fingerprint() => {
                Some((first(&cp)?, cp.epoch))
            }
            Some(_) => {
                return Err(invalid(
                    "reasoning program",
                    "stored schema or rules differ",
                ));
            }
            None => None,
        };
        let water = Watermarks::new(initial)?;
        let core = Core {
            storage: storage.clone(),
            catalog,
            branch: branch.clone(),
            program: program.clone(),
            budget,
            cache: None,
            water: water.clone(),
            suspended: None,
        };
        Ok(Self {
            branch,
            program,
            storage,
            worker: Worker::new(core)?,
            water,
        })
    }
    pub fn program(&self) -> &Program {
        &self.program
    }

    /// Check whole proof branches at one business instant. The returned proof
    /// contains only an authorized derivation and its taint. Permission checks
    /// execute outside the worker, so a security plugin can call other services.
    pub async fn authorized_proof(
        &self,
        ctx: &AuthContext,
        key: Triple,
        security: &dyn SecurityEvaluator,
    ) -> Result<Option<Proof>> {
        if ctx.snapshot.branch != self.branch {
            return Err(Error::PermissionDenied);
        }
        let at = ctx
            .snapshot
            .valid_at
            .ok_or_else(|| invalid("valid_at", "a proof requires a business instant"))?;
        let epoch = ctx.snapshot.commit;
        let handles = self
            .worker
            .call(move |core| {
                block_on(async {
                    let budget = core.budget;
                    let pinned = core.pinned(epoch).await?;
                    let handles = core
                        .at(pinned)
                        .await?
                        .engine
                        .leaf_handles(key, at, &budget)
                        .map_err(|e| engine_error(&core.program, pinned, e))?;
                    Ok((pinned, handles))
                })
            })
            .await?;
        let (epoch, handles) = handles;
        let mut pinned_ctx = ctx.clone();
        pinned_ctx.snapshot.commit = epoch;
        let mask = security.filter_facts(&pinned_ctx, &handles).await?;
        let mut allowed = BTreeSet::new();
        for i in mask {
            let h = handles.get(i as usize).ok_or(Error::PermissionDenied)?;
            allowed.insert(handle_key(h));
        }
        self.worker
            .call(move |core| {
                block_on(async {
                    let budget = core.budget;
                    core.at(epoch)
                        .await?
                        .engine
                        .authorize(key, at, |h| allowed.contains(&handle_key(h)), &budget)
                        .map_err(|e| engine_error(&core.program, epoch, e))
                })
            })
            .await
    }
}

fn handle_key(h: &FactHandle) -> (FactId, TenantId, Arc<str>, TrustTier, Arc<PolicyTagSet>) {
    (
        h.id,
        h.tenant,
        h.namespace.clone(),
        h.trust,
        h.policy_tags.clone(),
    )
}

#[async_trait]
impl ReasoningScheduler for ReasoningSession {
    async fn submit_committed(&self, branch: &BranchName, epoch: CommitEpoch) -> Result<()> {
        if branch != &self.branch {
            return Err(Error::PermissionDenied);
        }
        self.worker.call(move |c| block_on(c.advance(epoch))).await
    }
    async fn submit_delta(&self, epoch: CommitEpoch, delta: FactDeltaBatch) -> Result<()> {
        if delta.changes.iter().any(|c| {
            c.fact.handle.tenant != self.branch.tenant || c.fact.handle.kind != FactKind::Stated
        }) {
            return Err(Error::PermissionDenied);
        }
        // Notifications can be duplicated or arrive out of order. The scoped
        // durable journal supplies the authoritative committed rows.
        self.submit_committed(&self.branch, epoch).await
    }
    async fn wait_entailed(&self, target: CommitEpoch, timeout: Duration) -> Result<CommitEpoch> {
        let started = Instant::now();
        loop {
            let remain = timeout.saturating_sub(started.elapsed());
            // The clock also bounds an asynchronous checkpoint read against a
            // remote backend. The first poll permits an immediate cached hit
            // even with a zero deadline.
            let probe = self.storage.entailed_checkpoint(&self.branch, None);
            let tick = self
                .water
                .wait(target, remain.min(Duration::from_millis(100)));
            futures_util::pin_mut!(tick);
            let observed = match select(probe, tick).await {
                Either::Right((event, _)) => event,
                Either::Left((result, clock)) => {
                    if let Some(cp) = result? {
                        if cp.schema != self.program.schema()
                            || cp.rules != self.program.fingerprint()
                        {
                            return Err(invalid("reasoning program", "incompatible watermark"));
                        }
                        if target < first(&cp)? {
                            return Err(Error::NotEntailed {
                                requested: target,
                                available: Some(cp.epoch),
                            });
                        }
                        if cp.epoch >= target {
                            return Ok(cp.epoch);
                        }
                    }
                    clock.await
                }
            };
            match observed {
                Err(Error::Timeout { .. }) if started.elapsed() >= timeout => {
                    return Err(Error::Timeout {
                        operation: "wait_entailed",
                        timeout,
                    });
                }
                Err(Error::Timeout { .. }) => continue,
                result => return result,
            }
        }
    }
    async fn explain_fact(&self, id: FactId, exact_wmc: bool) -> Result<DerivationProofDag> {
        if exact_wmc {
            return Err(Error::Unsupported {
                operation: "exact proof probability",
            });
        }
        self.worker
            .call(move |core| {
                block_on(async {
                    let budget = core.budget;
                    let program = core.program.clone();
                    let cp = core
                        .storage
                        .entailed_checkpoint(&core.branch, None)
                        .await?
                        .ok_or(Error::NotFound {
                            kind: "inferred fact",
                            key: format!("{id:?}"),
                        })?;
                    let state = core.at(cp.epoch).await?;
                    let missing = || Error::NotFound {
                        kind: "inferred fact",
                        key: format!("{id:?}"),
                    };
                    let key = *state.keys.get(&id).ok_or_else(missing)?;
                    let span = state
                        .engine
                        .inferred_for(&key)
                        .into_iter()
                        .next()
                        .ok_or_else(missing)?;
                    let proof = state
                        .engine
                        .authorize(key, TimestampNs(span.start), |_| true, &budget)
                        .map_err(|e| engine_error(&program, cp.epoch, e))?
                        .ok_or_else(missing)?;
                    let mut derivations = Vec::new();
                    for (k, rule, premises) in proof.derivations {
                        let premises = premises
                            .into_iter()
                            .map(|p| match p {
                                Premise::Stated(id) => Ok(id),
                                Premise::Inferred(key) => state.id(&key).ok_or_else(missing),
                            })
                            .collect::<Result<Vec<_>>>()?;
                        derivations.push(Derivation {
                            rule: rule.into(),
                            premises: premises.into(),
                            conclusion: state.id(&k).ok_or_else(missing)?,
                        });
                    }
                    Ok(DerivationProofDag {
                        root: id,
                        derivations,
                        exact_probability: None,
                    })
                })
            })
            .await
    }
}
