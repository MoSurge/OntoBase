//! Two-phase reads pin the source epoch before handing evidence to an external evaluator.
use super::*;
use crate::engine::Engine;

#[derive(Clone, Copy)]
pub(super) enum Relation {
    Conflicts,
    Aliases(NodeId),
}

/// One authorized L1 match and the maximal portion of its business interval
/// in which that particular witness survives governance at this source epoch.
#[derive(Clone, Debug)]
pub struct EffectiveL1Match {
    pub witness: crate::program::L1Match,
    pub valid: ValidInterval,
}

impl ReasoningSession {
    pub(super) async fn historical_aliases(
        &self,
        ctx: &AuthContext,
        subject: NodeId,
        security: &dyn SecurityEvaluator,
    ) -> Result<Vec<AliasFact>> {
        if ctx.snapshot.branch != self.branch || ctx.snapshot.valid_at.is_some() {
            return Err(Error::PermissionDenied);
        }
        let started = Instant::now();
        let read = async {
            let manifest = self
                .catalog
                .read_manifest(&self.branch, Some(ctx.snapshot.commit))
                .await?;
            if manifest.commit > ctx.snapshot.commit {
                return Err(Error::PermissionDenied);
            }
            let (state, budget) = self
                .pin_materialization(
                    &manifest,
                    EntailmentRead::EventualSnapshot,
                    self.budget,
                    started,
                )
                .await?;
            if state.epoch != manifest.commit {
                return Err(Error::NotEntailed {
                    requested: manifest.commit,
                    available: Some(state.epoch),
                });
            }
            let mut pinned = ctx.clone();
            pinned.snapshot.commit = state.epoch;
            let mut work = Work::new(&budget);
            let fail = |e| public_error(engine_error(&self.program, state.epoch, e));
            let rows = state
                .engine
                .alias_history_candidates(subject, &mut work)
                .map_err(fail)?;
            let (slots, handles): (Vec<_>, Vec<_>) = rows
                .into_iter()
                .map(|r| (Source::from(&r), r.handle))
                .unzip();
            let certificate = security.historical_grants(&pinned, &handles).await?;
            let intervals = certificate.into_rows(slots.len())?;
            work.visit(slots.len()).map_err(fail)?;
            work.allocate(slots.len().saturating_mul(96))
                .map_err(fail)?;
            let grants = slots.into_iter().zip(intervals).collect();
            let aliases = state
                .engine
                .alias_history(subject, &grants, &mut work)
                .map_err(fail)?;
            work.visit(0).map_err(fail)?;
            Ok(aliases)
        };
        let clock = self
            .water
            .deadline(self.budget.timeout.saturating_sub(started.elapsed()));
        futures_util::pin_mut!(read, clock);
        match select(read, clock).await {
            Either::Left((result, _)) => result,
            Either::Right((Err(err), _)) => Err(err),
            Either::Right((Ok(_), _)) => Err(Error::Timeout {
                operation: "alias history",
                timeout: self.budget.timeout,
            }),
        }
    }
    /// Governed L1 view. The physical witness retains its asserted interval for audit.
    pub async fn query_l1(
        &self,
        ctx: &AuthContext,
        query: L1Query,
        budget: crate::program::L1QueryBudget,
        security: &dyn SecurityEvaluator,
    ) -> Result<Vec<EffectiveL1Match>> {
        if ctx.snapshot.branch != self.branch {
            return Err(Error::PermissionDenied);
        }
        let start = Instant::now();
        let mut pinned = ctx.clone();
        let snapshot = self
            .catalog
            .read_manifest(&self.branch, Some(ctx.snapshot.commit))
            .await?;
        if snapshot.branch != self.branch
            || snapshot.schema != self.program.schema()
            || snapshot.commit > ctx.snapshot.commit
        {
            return Err(invalid(
                "L1 snapshot",
                "manifest does not match this session",
            ));
        }
        pinned.snapshot.commit = snapshot.commit;
        let rows = self
            .program
            .query_l1_slots(
                &*self.storage,
                &*self.catalog,
                security,
                &pinned,
                query,
                budget,
            )
            .await?;
        if !self.program.has_constraints() || rows.is_empty() {
            return Ok(rows
                .into_iter()
                .map(|(witness, _)| EffectiveL1Match {
                    valid: witness.source.fact.valid,
                    witness,
                })
                .collect());
        }
        let requested = pinned.snapshot.commit;
        let at = pinned.snapshot.valid_at;
        self.worker
            .call(move |core| {
                block_on(async {
                    let b = Budget {
                        max_candidates: core.budget.max_candidates.min(budget.max_work),
                        max_bytes: core.budget.max_bytes.min(budget.max_bytes),
                        timeout: core
                            .budget
                            .timeout
                            .min(budget.timeout)
                            .saturating_sub(start.elapsed()),
                        ..core.budget
                    };
                    let mut work = Work::new(&b);
                    let program = core.program.clone();
                    let e = &core.at(requested).await?.engine;
                    let mut result = Vec::new();
                    for (witness, original) in rows {
                        let physical = FactRecord {
                            valid: original,
                            ..witness.source.fact.clone()
                        };
                        let ranges = e
                            .unquarantined_intervals(&physical, at, &mut work)
                            .map_err(|err| engine_error(&program, requested, err))?;
                        for valid in ranges {
                            let Some(valid) = valid.intersection(witness.source.fact.valid) else {
                                continue;
                            };
                            if result.len() == budget.max_results {
                                return Err(invalid("L1 scan budget", "result limit exceeded"));
                            }
                            work.allocate(size_of::<EffectiveL1Match>())
                                .map_err(|err| engine_error(&program, requested, err))?;
                            result.push(EffectiveL1Match {
                                witness: witness.clone(),
                                valid,
                            });
                        }
                    }
                    Ok(result)
                })
            })
            .await
            .map_err(public_error)
    }

    pub(super) async fn semantic_read<T: Send + 'static>(
        &self,
        ctx: &AuthContext,
        relation: Relation,
        security: &dyn SecurityEvaluator,
        read: impl FnOnce(
            &Engine,
            TimestampNs,
            &BTreeSet<Source>,
            &Budget,
        ) -> std::result::Result<T, EngineError>
        + Send
        + 'static,
    ) -> Result<T> {
        if ctx.snapshot.branch != self.branch {
            return Err(Error::PermissionDenied);
        }
        let at = ctx
            .snapshot
            .valid_at
            .ok_or_else(|| invalid("valid_at", "expected a business instant"))?;
        let requested = ctx.snapshot.commit;
        let start = Instant::now();
        let (epoch, rows) = self
            .worker
            .call(move |core| {
                block_on(async {
                    let epoch = core.pinned(requested).await?;
                    let b = core.budget;
                    let program = core.program.clone();
                    let e = &core.at(epoch).await?.engine;
                    let rows = match relation {
                        Relation::Conflicts => e.conflict_candidates(&program, at, &b),
                        Relation::Aliases(node) => e.alias_candidates(node, at.0, &b),
                    }
                    .map_err(|err| engine_error(&core.program, epoch, err))?;
                    Ok((epoch, rows))
                })
            })
            .await
            .map_err(public_error)?;
        let mut pinned_ctx = ctx.clone();
        pinned_ctx.snapshot.commit = epoch;
        let (slots, handles): (Vec<_>, Vec<_>) = rows
            .into_iter()
            .map(|row| (Source::from(&row), row.handle))
            .unzip();
        let mask = security.filter_facts(&pinned_ctx, &handles).await?;
        let allowed = mask
            .iter()
            .map(|i| {
                slots
                    .get(i as usize)
                    .copied()
                    .ok_or(Error::PermissionDenied)
            })
            .collect::<Result<BTreeSet<_>>>()?;
        self.worker
            .call(move |core| {
                block_on(async {
                    let b = Budget {
                        timeout: core.budget.timeout.saturating_sub(start.elapsed()),
                        ..core.budget
                    };
                    read(&core.at(epoch).await?.engine, at, &allowed, &b)
                        .map_err(|err| engine_error(&core.program, epoch, err))
                })
            })
            .await
            .map_err(public_error)
    }

    pub(super) async fn simulate(
        &self,
        ctx: &AuthContext,
        mut request: SandboxRequest,
        security: &dyn SecurityEvaluator,
        texts: &std::collections::BTreeMap<u64, String>,
    ) -> Result<SandboxEvidence> {
        if ctx.snapshot.branch != self.branch {
            return Err(Error::PermissionDenied);
        }
        if ctx.snapshot.valid_at.is_none() {
            return Err(invalid(
                "valid_at",
                "a hypothesis requires a business instant",
            ));
        }
        let maximum = self.budget;
        let b = &mut request.budget;
        b.max_candidates = b.max_candidates.min(maximum.max_candidates);
        b.max_bytes = b.max_bytes.min(maximum.max_bytes);
        b.max_derived = b.max_derived.min(maximum.max_derived);
        b.max_depth = b.max_depth.min(maximum.max_depth);
        b.timeout = b.timeout.min(maximum.timeout);
        let timeout = b.timeout;
        let started = Instant::now();
        let task = async {
            let epoch = ctx.snapshot.commit;
            let manifest = self
                .catalog
                .read_manifest(&self.branch, Some(epoch))
                .await?;
            if manifest.branch != self.branch
                || manifest.commit != epoch
                || manifest.schema != self.program.schema()
            {
                return Err(invalid(
                    "sandbox snapshot",
                    "source commit or schema does not match the session",
                ));
            }
            self.storage
                .check_stated_snapshot_readonly(&ctx.snapshot)
                .await?;
            request.budget.timeout = timeout.saturating_sub(started.elapsed());
            let result = crate::sandbox::simulate_with_texts(
                &self.program,
                &self.ontology,
                &*self.storage,
                security,
                ctx,
                &request,
                texts,
            )
            .await?;
            if started.elapsed() >= timeout {
                return Err(Error::Timeout {
                    operation: "what_if",
                    timeout,
                });
            }
            Ok(result)
        };
        let clock = self.water.deadline(timeout);
        futures_util::pin_mut!(task, clock);
        match select(task, clock).await {
            Either::Left((result, _)) => result,
            Either::Right((Err(e), _)) => Err(e),
            Either::Right((Ok(_), _)) => Err(Error::Timeout {
                operation: "what_if",
                timeout,
            }),
        }
    }
}
