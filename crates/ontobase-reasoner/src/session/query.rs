//! Immutable query-owned entailment. Inline drafts never enter Core::cache.
use super::*;
use crate::sandbox::Demand;
mod rdf;

fn cap(bound: Budget, request: Budget) -> Budget {
    Budget {
        max_candidates: bound.max_candidates.min(request.max_candidates),
        max_derived: bound.max_derived.min(request.max_derived),
        max_depth: bound.max_depth.min(request.max_depth),
        max_bytes: bound.max_bytes.min(request.max_bytes),
        timeout: bound.timeout.min(request.timeout),
    }
}

// Never expose the *remaining* allowance at the point of failure: it depends
// on private source rows. Return the original cap and redact rule / SCC.
fn pin_error(error: Error, epoch: CommitEpoch, budget: Budget) -> Error {
    let Error::ReasoningBudget {
        resource, limit, ..
    } = error
    else {
        return error;
    };
    let limit = match resource {
        "inline changes" | "inline commits" => limit,
        "depth" => budget.max_depth,
        "query replay derivations" | "derivations" => budget.max_derived,
        name if name.ends_with("bytes") => budget.max_bytes,
        name if name.contains("time (") => {
            return Error::Timeout {
                operation: "query entailment replay",
                timeout: budget.timeout,
            };
        }
        _ => budget.max_candidates,
    };
    Error::ReasoningBudget {
        epoch,
        resource,
        limit,
        used: limit.saturating_add(1),
        rule: None,
        stratum: None,
    }
}

struct Pinned {
    branch: BranchName,
    scope: Option<AuthContext>,
    // Global governance keeps its complete effective support graph; only these
    // authorized physical witnesses and intervals may be exposed by RDF.
    grants: Option<BTreeMap<(FactId, Triple), Vec<ValidInterval>>>,
    state: Arc<Materialization>,
    program: Arc<Program>,
    retained: Option<(usize, std::time::Duration)>,
    maximum: Budget,
}

impl ReasoningSession {
    pub(super) async fn query_view(
        &self,
        manifest: &SemanticSnapshot,
        mode: EntailmentRead,
        request: Budget,
    ) -> Result<Arc<dyn QueryEntailment>> {
        let budget = cap(self.budget, request);
        let (state, remaining) = self
            .pin_materialization(manifest, mode, budget, Instant::now())
            .await?;
        Ok(Arc::new(Pinned {
            branch: self.branch.clone(),
            scope: None,
            grants: None,
            state,
            program: self.program.clone(),
            retained: None,
            maximum: remaining,
        }))
    }

    pub(super) async fn authorized_view(
        &self,
        manifest: &SemanticSnapshot,
        ctx: &AuthContext,
        roots: RdfStatedCommit,
        request: Budget,
    ) -> Result<Arc<dyn QueryEntailment>> {
        let budget = cap(self.budget, request);
        let epoch = ctx.snapshot.commit;
        if ctx.snapshot.branch != self.branch
            || manifest.branch != self.branch
            || manifest.commit != epoch
            || roots.native.epoch != epoch
            || manifest.schema != self.program.schema()
            || roots.native.schema != manifest.schema
        {
            return Err(Error::PermissionDenied);
        }
        let mut replay = materialization::Replay::query(budget, Instant::now());
        let read = async {
            let cp = self
                .storage
                .entailed_checkpoint(&self.branch, Some(epoch))
                .await?;
            if let Some(cp) = cp {
                if cp.schema != manifest.schema || cp.rules != self.program.fingerprint() {
                    return Err(invalid(
                        "authorized reasoning roots",
                        "incompatible checkpoint",
                    ));
                }
                if cp.epoch == epoch {
                    return Ok(());
                }
                return Err(Error::NotEntailed {
                    requested: epoch,
                    available: Some(cp.epoch),
                });
            }
            // An unopened genesis has no persisted watermark. Verify the
            // actual empty source transaction before evaluating a first import.
            if epoch == CommitEpoch(0) && manifest.schema == SchemaEpoch(0) {
                let base = Materialization::next(&*self.storage, &self.branch, None, epoch).await?;
                if base.native.epoch == epoch
                    && base.native.schema == manifest.schema
                    && base.native.changes.is_empty()
                    && base.members.is_empty()
                {
                    return Ok(());
                }
            }
            Err(Error::NotEntailed {
                requested: epoch,
                available: None,
            })
        };
        let timer = self.water.deadline(replay.remaining()?.timeout);
        futures_util::pin_mut!(read, timer);
        match select(read, timer).await {
            Either::Left((result, _)) => result?,
            Either::Right((result, _)) => {
                result?;
                return Err(invalid("query deadline", "unexpected watermark"));
            }
        };
        let state = Materialization::authorized(&self.program, ctx, &roots, &mut replay)
            .map_err(|e| pin_error(e, epoch, budget))?;
        Ok(Arc::new(Pinned {
            branch: self.branch.clone(),
            scope: Some(ctx.clone()),
            grants: None,
            state: Arc::new(state),
            program: self.program.clone(),
            // Reuse the materializer's per-source/member, identity, program,
            // slice and support debits (including temporary work) as a conservative
            // admission charge. Expanded explanations are NOT retained.
            retained: Some((
                budget
                    .max_bytes
                    .saturating_sub(replay.remaining()?.max_bytes),
                self.budget.timeout,
            )),
            maximum: replay.remaining()?,
        }))
    }

    pub(super) async fn global_rdf_view(
        &self,
        manifest: &SemanticSnapshot,
        ctx: &AuthContext,
        roots: RdfStatedCommit,
        proposed: &[RdfMemberChange],
        request: Budget,
    ) -> Result<Arc<dyn QueryEntailment>> {
        if !self.program.has_constraints() {
            return self.authorized_view(manifest, ctx, roots, request).await;
        }
        let epoch = ctx.snapshot.commit;
        if self.branch != ctx.snapshot.branch
            || manifest.branch != self.branch
            || manifest.commit != epoch
            || manifest.schema != self.program.schema()
            || roots.native.schema != manifest.schema
            || roots.native.epoch != epoch
        {
            return Err(Error::PermissionDenied);
        }
        let (mut state, limit) = self
            .pin_materialization(
                manifest,
                EntailmentRead::ReadMyWrites,
                cap(self.budget, request),
                Instant::now(),
            )
            .await?;
        let mut replay = materialization::Replay::query(limit, Instant::now());
        if !proposed.is_empty() {
            // Rebuild a metered private draft from immutable source rows.
            // Cloning the whole historical proof/index state before charging
            // would let a small preview exceed its caller's memory budget.
            let count = state
                .engine
                .source_index()
                .len()
                .saturating_add(proposed.len());
            replay.debit(
                epoch,
                count,
                0,
                count.saturating_mul(3 * size_of::<RdfMemberChange>() + 192),
            )?;
            let replaced = proposed
                .iter()
                .map(|m| m.change.fact.handle.id)
                .collect::<BTreeSet<_>>();
            let mut snapshot = RdfStatedCommit {
                native: StatedCommit {
                    epoch,
                    schema: manifest.schema,
                    changes: Vec::new(),
                },
                members: Vec::new(),
            };
            for (slot, root) in state.engine.source_index() {
                let change = FactChange {
                    kind: ChangeKind::Insert,
                    fact: root.as_ref().clone(),
                };
                if let Some(terms) = state.engine.member_terms(slot) {
                    if !replaced.contains(&root.handle.id) {
                        snapshot.members.push(RdfMemberChange {
                            change,
                            terms: terms.clone(),
                        });
                    }
                } else {
                    snapshot.native.changes.push(change);
                }
            }
            snapshot.members.extend(
                proposed
                    .iter()
                    .filter(|c| c.change.kind == ChangeKind::Insert)
                    .cloned(),
            );
            let mut history = ctx.clone();
            history.snapshot.valid_at = None;
            let draft =
                Materialization::authorized(&self.program, &history, &snapshot, &mut replay)?;
            state = Arc::new(draft);
        }
        let limit = replay.remaining()?;
        let mut work = Work::new(&limit);
        let mut grants = BTreeMap::<_, Vec<ValidInterval>>::new();
        for c in roots
            .native
            .changes
            .iter()
            .chain(roots.members.iter().map(|m| &m.change))
        {
            work.visit(1)
                .and_then(|()| work.allocate(128))
                .map_err(|e| engine_error(&self.program, epoch, e))?;
            grants
                .entry((c.fact.handle.id, Source::from(&c.fact).triple))
                .or_default()
                .push(c.fact.valid);
        }
        for spans in grants.values_mut() {
            *spans = ValidInterval::union(std::mem::take(spans));
        }
        Ok(Arc::new(Pinned {
            branch: self.branch.clone(),
            scope: Some(ctx.clone()),
            grants: Some(grants),
            state,
            program: self.program.clone(),
            retained: None,
            maximum: work.remaining(),
        }))
    }

    pub(super) async fn pin_materialization(
        &self,
        manifest: &SemanticSnapshot,
        mode: EntailmentRead,
        request: Budget,
        started: Instant,
    ) -> Result<(Arc<Materialization>, Budget)> {
        let budget = cap(self.budget, request);
        let read = self.pin_state(manifest, mode, budget, started);
        let timer = self
            .water
            .deadline(budget.timeout.saturating_sub(started.elapsed()));
        futures_util::pin_mut!(read, timer);
        match select(read, timer).await {
            Either::Left((result, _)) => {
                result.map_err(|error| pin_error(error, manifest.commit, budget))
            }
            Either::Right((Err(Error::Timeout { .. }), _)) => Err(Error::Timeout {
                operation: "pin query entailment",
                timeout: budget.timeout,
            }),
            Either::Right((Err(error), _)) => Err(error),
            Either::Right((Ok(_), _)) => Err(invalid("query deadline", "unexpected watermark")),
        }
    }

    async fn pin_state(
        &self,
        manifest: &SemanticSnapshot,
        mode: EntailmentRead,
        budget: Budget,
        started: Instant,
    ) -> Result<(Arc<Materialization>, Budget)> {
        if manifest.branch != self.branch || manifest.schema != self.program.schema() {
            return Err(invalid("query snapshot", "wrong branch or program schema"));
        }
        let mut replay = materialization::Replay::query(budget, started);
        let requested = manifest.commit;
        if matches!(mode, EntailmentRead::ReadMyWrites) {
            self.wait_entailed(requested, replay.remaining()?.timeout)
                .await?;
        }
        let cp = self
            .storage
            .entailed_checkpoint(&self.branch, Some(requested))
            .await?
            .ok_or(Error::NotEntailed {
                requested,
                available: None,
            })?;
        if cp.rules != self.program.fingerprint()
            || cp.schema != manifest.schema
            || cp.epoch > requested
        {
            return Err(invalid("query snapshot", "incompatible checkpoint"));
        }
        if matches!(mode, EntailmentRead::ReadMyWrites) && cp.epoch != requested {
            return Err(Error::NotEntailed {
                requested,
                available: Some(cp.epoch),
            });
        }
        let inline =
            matches!(mode, EntailmentRead::StrictInlineDelta { .. }) && cp.epoch < requested;
        if inline
            && matches!(
                mode,
                EntailmentRead::StrictInlineDelta { max_commits: 0, .. }
            )
        {
            materialization::limit(requested, "inline commits", 1, 0)?;
        }
        let cached = if inline {
            None
        } else {
            let checkpoint = cp.clone();
            // The only job allowed on the shared writer is a bounded Arc lookup.
            // No queued job performs request I/O or changes the published cache.
            self.worker
                .call(move |core| {
                    Ok(core
                        .cache
                        .as_ref()
                        .filter(|state| {
                            state.epoch == checkpoint.epoch
                                && state.checkpoint(&core.program) == checkpoint
                        })
                        .cloned())
                })
                .await?
        };
        let state = if let Some(state) = cached {
            state
        } else {
            let mut draft = Materialization::recover_in(
                &*self.storage,
                &self.branch,
                &self.program,
                &mut replay,
                &cp,
            )
            .await?;
            if let EntailmentRead::StrictInlineDelta {
                max_changes,
                max_commits,
            } = mode
            {
                let mut changes = 0usize;
                let mut commits = 0usize;
                while draft.epoch < requested {
                    commits = commits.saturating_add(1);
                    materialization::limit(requested, "inline commits", commits, max_commits)?;
                    replay.remaining()?;
                    let source = Materialization::next(
                        &*self.storage,
                        &self.branch,
                        Some(draft.epoch),
                        requested,
                    )
                    .await?;
                    changes = changes
                        .saturating_add(source.native.changes.len())
                        .saturating_add(source.members.len());
                    materialization::limit(requested, "inline changes", changes, max_changes)?;
                    draft.apply_source(&self.branch, &self.program, &mut replay, &source)?;
                }
            }
            Arc::new(draft)
        };
        Ok((state, replay.remaining()?))
    }
}

impl Pinned {
    fn error(&self, e: EngineError) -> Error {
        public_error(engine_error(&self.program, self.state.epoch, e))
    }
    fn matches(&self, triple: Triple, q: L1Query, work: &mut Work<'_>) -> Result<Vec<Triple>> {
        if let Some(hit) = self.program.type_match(triple, q) {
            let matches = q
                .object
                .filter(|_| hit && q.subject.is_none_or(|s| s == triple.subject));
            return Ok(matches
                .map(|object| Triple { object, ..triple })
                .into_iter()
                .collect());
        }
        let logical = self
            .program
            .try_rewrite(&triple, || {
                work.visit(1)?;
                work.allocate(2 * size_of::<Triple>())
            })
            .map_err(|e| self.error(e))?;
        Ok(logical
            .into_iter()
            .filter(|k| {
                k.predicate == q.predicate
                    && q.subject.is_none_or(|s| s == k.subject)
                    && q.object.is_none_or(|o| o == k.object)
            })
            .collect())
    }
    /// Partition each structurally stable proof slice at every leaf's actual
    /// authorization transition. The grounded proof solver then intersects AND
    /// premises and unions alternative complete proofs, including cyclic SCCs.
    async fn visible_proofs(
        &self,
        ctx: &AuthContext,
        key: Triple,
        coverage: ValidInterval,
        evidence: &dyn QueryEvidence,
        work: &mut Work<'_>,
    ) -> Result<Vec<(ValidInterval, TrustTier)>> {
        let engine = &self.state.engine;
        let history = ctx.snapshot.valid_at.is_none();
        let scope = match ctx.snapshot.valid_at {
            Some(t) => match coverage.intersection(ValidInterval::at(t)) {
                Some(slice) => slice,
                None => return Ok(Vec::new()),
            },
            None => coverage,
        };
        let mut changes = engine.change_times(scope.into()).peekable();
        let mut visible = Vec::<(ValidInterval, TrustTier)>::new();
        while let Some(start) = changes.next() {
            let end = changes.peek().copied().map(TimestampNs).or(scope.end());
            let slice = ValidInterval::new(TimestampNs(start), end)?;
            let leaves = engine
                .candidate_leaves(key, slice.start(), work)
                .map_err(|e| self.error(e))?;
            work.allocate(leaves.len().saturating_mul(size_of::<FactRecord>() + 96))
                .map_err(|e| self.error(e))?;
            let records = leaves
                .iter()
                .map(|(s, _)| {
                    engine
                        .source_for(s)
                        .cloned()
                        .ok_or_else(|| invalid("proof", "dangling leaf"))
                })
                .collect::<Result<Vec<_>>>()?;
            let grants = if history {
                evidence
                    .historical_grants(ctx, &records)
                    .await?
                    .into_rows(records.len())?
            } else {
                HistoryGrants::from_mask(
                    &evidence.allowed(ctx, &records).await?,
                    records.len(),
                    slice,
                )?
                .into_rows(records.len())?
            };
            let mut events = BTreeMap::<TimestampNs, Vec<(Source, bool)>>::new();
            events.entry(slice.start()).or_default();
            for (((slot, _), record), intervals) in leaves.iter().zip(&records).zip(grants) {
                for interval in intervals {
                    work.visit(1).map_err(|e| self.error(e))?;
                    let Some(overlap) = interval
                        .intersection(record.valid)
                        .and_then(|r| r.intersection(slice))
                    else {
                        continue;
                    };
                    work.allocate(2 * (96 + size_of::<Source>()))
                        .map_err(|e| self.error(e))?;
                    events
                        .entry(overlap.start())
                        .or_default()
                        .push((*slot, true));
                    if let Some(t) = overlap.end()
                        && Some(t) != end
                    {
                        events.entry(t).or_default().push((*slot, false));
                    }
                }
            }
            let mut allowed = BTreeSet::new();
            let mut transitions = events.into_iter().peekable();
            while let Some((at, updates)) = transitions.next() {
                for (slot, enabled) in updates {
                    if enabled {
                        allowed.insert(slot);
                    } else {
                        allowed.remove(&slot);
                    }
                }
                let until = transitions.peek().map(|(at, _)| *at).or(end);
                let proof = engine
                    .authorize_with_work(key, at, |slot, _| allowed.contains(&slot), work)
                    .map_err(|e| self.error(e))?;
                if let Some(proof) = proof {
                    if let Some((previous, tier)) = visible.last_mut()
                        && *tier == proof.trust
                        && previous.end() == Some(at)
                    {
                        *previous = ValidInterval::new(previous.start(), until)?;
                    } else {
                        work.allocate(size_of::<(ValidInterval, TrustTier)>())
                            .map_err(|e| self.error(e))?;
                        visible.push((ValidInterval::new(at, until)?, proof.trust));
                    }
                }
            }
        }
        Ok(visible)
    }
}

/// Seek inverse and subject-unbound preimages through the predicate/object
/// index. Visiting an unrelated predicate must never change the work count.
fn candidates<K: Ord + Copy, V>(
    map: &BTreeMap<K, V>,
    predicates: &crate::engine::PredicateRows<K>,
    goals: &BTreeSet<Demand>,
    lower: impl Fn(Triple) -> K,
    triple: impl Fn(K) -> Triple,
    work: &mut Work<'_>,
) -> std::result::Result<BTreeSet<K>, EngineError> {
    let mut found = BTreeSet::new();
    let mut add = |k, work: &mut Work<'_>| {
        if found.insert(k) {
            work.allocate(96)?;
        }
        Ok(())
    };
    let floor = ConceptId::new(0, 0).map_err(|_| EngineError::Invalid("minimum concept id"))?;
    let floor = EncodedValue::node(NodeId::Concept(floor));
    for goal in goals {
        let Some(s) = goal.subject.and_then(crate::program::object_node) else {
            if goal.subject.is_none()
                && let Some(objects) = predicates.objects(goal.predicate)
            {
                match goal.object {
                    Some(o) => {
                        if let Some(rows) = objects.get(&o) {
                            for &key in rows {
                                work.visit(1)?;
                                add(key, work)?;
                            }
                        }
                    }
                    None => {
                        for &key in objects.values().flatten() {
                            work.visit(1)?;
                            add(key, work)?;
                        }
                    }
                }
            }
            continue;
        };
        let first = Triple {
            subject: s,
            predicate: goal.predicate,
            object: goal.object.unwrap_or(floor),
        };
        for (&key, _) in map.range(lower(first)..) {
            let k = triple(key);
            if k.subject != s
                || k.predicate != goal.predicate
                || goal.object.is_some_and(|o| o != k.object)
            {
                break;
            }
            work.visit(1)?;
            add(key, work)?;
        }
    }
    Ok(found)
}

impl Pinned {
    fn check_scope(&self, ctx: &AuthContext) -> Result<()> {
        if ctx.snapshot.branch != self.branch
            || ctx.snapshot.commit != self.epoch()
            || self.scope.as_ref().is_some_and(|s| {
                s.principal != ctx.principal
                    || s.namespace != ctx.namespace
                    || s.policy_tags != ctx.policy_tags
                    || s.snapshot
                        .valid_at
                        .is_some_and(|t| ctx.snapshot.valid_at != Some(t))
            })
        {
            return Err(Error::PermissionDenied);
        }
        Ok(())
    }
    fn instant(&self, ctx: &AuthContext) -> Result<TimestampNs> {
        self.check_scope(ctx)?;
        ctx.snapshot
            .valid_at
            .ok_or_else(|| invalid("valid_at", "a point evidence view requires an instant"))
    }
    async fn granted_rows(
        &self,
        ctx: &AuthContext,
        evidence: &dyn QueryEvidence,
        rows: &[FactRecord],
        work: &mut Work<'_>,
    ) -> Result<BTreeSet<Source>> {
        let mut allowed = BTreeSet::new();
        for i in evidence.allowed(ctx, rows).await? {
            let row = rows.get(i as usize).ok_or(Error::PermissionDenied)?;
            work.visit(1)
                .and_then(|()| work.allocate(96))
                .map_err(|e| self.error(e))?;
            allowed.insert(Source::from(row));
        }
        Ok(allowed)
    }
    async fn proof_leaves(
        &self,
        ctx: &AuthContext,
        key: Triple,
        at: TimestampNs,
        evidence: &dyn QueryEvidence,
        work: &mut Work<'_>,
    ) -> Result<BTreeSet<Source>> {
        let engine = &self.state.engine;
        let candidates = engine
            .candidate_leaves(key, at, work)
            .map_err(|e| self.error(e))?;
        work.allocate(candidates.len().saturating_mul(size_of::<FactRecord>()))
            .map_err(|e| self.error(e))?;
        let rows = candidates
            .iter()
            .map(|(slot, _)| {
                engine
                    .source_for(slot)
                    .cloned()
                    .ok_or_else(|| invalid("retrieval proof", "dangling source"))
            })
            .collect::<Result<Vec<_>>>()?;
        self.granted_rows(ctx, evidence, &rows, work).await
    }
}

fn visible_heads(
    evidence: &dyn QueryEvidence,
) -> impl Fn(Triple) -> std::result::Result<bool, EngineError> + '_ {
    move |key| {
        evidence
            .visible_endpoints(key)
            .map_err(|_| EngineError::Invalid("proof head endpoint grant unavailable"))
    }
}

#[async_trait]
impl QueryEntailment for Pinned {
    fn authorized_pin_v1(&self) -> Option<ontobase_traits::AuthorizedPinV1> {
        let (charge, timeout) = self.retained?;
        let branch = self.branch.clone();
        let scope = self.scope.clone()?;
        let state = self.state.clone();
        let program = self.program.clone();
        // Replay numeric allowances only. The elapsed time of the request
        // which built the pin has no bearing on a later reader.
        let envelope = Budget {
            timeout,
            ..self.maximum
        };
        Some((
            charge,
            Arc::new(move |request| {
                Arc::new(Pinned {
                    branch: branch.clone(),
                    scope: Some(scope.clone()),
                    grants: None,
                    state: state.clone(),
                    program: program.clone(),
                    retained: None,
                    maximum: cap(envelope, request),
                })
            }),
        ))
    }

    async fn rdf_projection(
        &self,
        ctx: &AuthContext,
        predicates: &BTreeSet<PredId>,
        endpoints: &dyn RdfEndpointGrants,
        budget: Budget,
    ) -> Result<(RdfQueryRows, Budget)> {
        self.project_rdf(ctx, predicates, endpoints, budget).await
    }
    async fn alias_facts(
        &self,
        ctx: &AuthContext,
        subject: NodeId,
        evidence: &dyn QueryEvidence,
        budget: Budget,
    ) -> Result<Vec<AliasFact>> {
        let at = self.instant(ctx)?;
        let budget = cap(self.maximum, budget);
        let mut work = Work::new(&budget);
        let engine = &self.state.engine;
        let candidates = engine
            .alias_candidates_in(subject, at.0, &mut work)
            .map_err(|e| self.error(e))?;
        let granted = self
            .granted_rows(ctx, evidence, &candidates, &mut work)
            .await?;
        let mut aliases = engine
            .alias_at(
                subject,
                at.0,
                |row| granted.contains(&Source::from(row)),
                &mut work,
            )
            .map_err(|e| self.error(e))?;
        for row in &mut aliases {
            row.fact.valid = ValidInterval::at(at);
        }
        work.visit(0).map_err(|e| self.error(e))?;
        Ok(aliases)
    }
    async fn explain(
        &self,
        ctx: &AuthContext,
        goal: Triple,
        options: ExplainOptions,
        evidence: &dyn QueryEvidence,
        budget: Budget,
    ) -> Result<Option<SnapshotExplanation>> {
        let at = self.instant(ctx)?;
        if !evidence.visible_endpoints(goal)? {
            return Ok(None);
        }
        let budget = cap(self.maximum, budget);
        let mut work = Work::new(&budget);
        let granted = self
            .proof_leaves(ctx, goal, at, evidence, &mut work)
            .await?;
        let result = self
            .state
            .engine
            .explain_with_work(
                goal,
                at,
                |slot, _| granted.contains(&slot),
                &options,
                Some(&visible_heads(evidence)),
                &mut work,
            )
            .map_err(|e| self.error(e))?;
        if let Some(result) = result {
            let projected = crate::explain::plugin_result(result);
            return Ok(Some(SnapshotExplanation {
                snapshot: ctx.snapshot.clone(),
                result: projected,
            }));
        }
        Ok(None)
    }
    async fn retrieval_proof(
        &self,
        ctx: &AuthContext,
        id: FactId,
        evidence: &dyn QueryEvidence,
        budget: Budget,
    ) -> Result<(Option<Arc<ProofNode>>, usize)> {
        let at = self.instant(ctx)?;
        let Some(&key) = self.state.keys.get(&id) else {
            return Ok((None, 1));
        };
        if !evidence.visible_endpoints(key)? {
            return Ok((None, 1));
        }
        let budget = cap(self.maximum, budget);
        let mut work = Work::new(&budget);
        let granted = self.proof_leaves(ctx, key, at, evidence, &mut work).await?;
        let tree = self
            .state
            .engine
            .retrieval_proof(
                key,
                at,
                |slot, _| granted.contains(&slot),
                &visible_heads(evidence),
                &mut work,
            )
            .map_err(|e| self.error(e))?;
        work.visit(0).map_err(|e| self.error(e))?;
        Ok((tree, work.stats.candidates))
    }
    async fn closure_rows(
        &self,
        ctx: &AuthContext,
        declared: &std::collections::BTreeSet<PredId>,
        all: bool,
        evidence: &dyn QueryEvidence,
        budget: Budget,
    ) -> Result<Vec<FactRecord>> {
        self.check_scope(ctx)?;
        let mut left = cap(self.maximum, budget);
        let started = Instant::now();
        let limit = left.timeout;
        let exhausted = || Error::ReasoningBudget {
            epoch: self.epoch(),
            stratum: None,
            rule: None,
            resource: "closure comparison",
            used: budget.max_candidates.saturating_add(1),
            limit: budget.max_candidates,
        };
        let debit = |counter: &mut usize, n: usize| -> Result<()> {
            *counter = counter.checked_sub(n).ok_or_else(exhausted)?;
            Ok(())
        };
        let clock = || {
            limit.checked_sub(started.elapsed()).ok_or(Error::Timeout {
                operation: "closure comparison",
                timeout: budget.timeout,
            })
        };
        let mut wanted = std::collections::BTreeSet::new();
        let mut visit = |p| -> Result<()> {
            clock()?;
            debit(&mut left.max_candidates, 1)?;
            if wanted.insert(p) {
                debit(&mut left.max_bytes, 64)?;
            }
            Ok(())
        };
        for &p in declared {
            visit(p)?;
        }
        if all {
            for source in self.state.engine.source_index().keys() {
                visit(source.triple.predicate)?;
            }
            for head in self.state.spans.keys() {
                visit(head.predicate)?;
            }
        }
        let mut out = Vec::new();
        for predicate in wanted {
            left.timeout = clock()?;
            let rows = self
                .scan(
                    ctx,
                    L1Query {
                        subject: None,
                        predicate,
                        object: None,
                    },
                    evidence,
                    left,
                )
                .await
                .map_err(|e| pin_error(e, self.epoch(), budget))?;
            debit(&mut left.max_candidates, rows.visits.saturating_add(1))?;
            debit(&mut left.max_derived, rows.facts.len())?;
            debit(
                &mut left.max_bytes,
                rows.facts.len().saturating_mul(2 * size_of::<FactRecord>()),
            )?;
            out.extend(rows.facts);
        }
        clock()?;
        Ok(out)
    }
    fn branch(&self) -> &BranchName {
        &self.branch
    }
    fn schema(&self) -> SchemaEpoch {
        self.program.schema()
    }
    fn epoch(&self) -> CommitEpoch {
        self.state.epoch
    }
    fn catalog_program(&self) -> bool {
        self.program.catalog_program()
    }
    fn rules(&self) -> [u8; 32] {
        self.program.fingerprint()
    }
    fn govern(
        &self,
        row: &FactRecord,
        at: Option<TimestampNs>,
        budget: Budget,
    ) -> Result<(Vec<ValidInterval>, usize)> {
        if row.handle.tenant != self.branch.tenant || row.handle.kind != FactKind::Stated {
            return Err(Error::PermissionDenied);
        }
        let root = if let Some(scope) = &self.scope {
            if scope.snapshot.valid_at.is_some_and(|t| at != Some(t)) {
                return Err(Error::PermissionDenied);
            }
            let Some(root) = self.state.engine.source_for(&Source::from(row)) else {
                return Ok((Vec::new(), 0));
            };
            if root.handle != row.handle {
                return Err(Error::PermissionDenied);
            }
            root
        } else {
            row
        };
        let budget = cap(self.maximum, budget);
        let mut work = Work::new(&budget);
        let intervals = self
            .state
            .engine
            .unquarantined_intervals(root, at, &mut work)
            .map_err(|e| self.error(e))?;
        Ok((
            ValidInterval::intersect_unions(&intervals, &[row.valid]),
            work.stats.candidates,
        ))
    }
    async fn scan(
        &self,
        ctx: &AuthContext,
        query: L1Query,
        evidence: &dyn QueryEvidence,
        budget: Budget,
    ) -> Result<ReasonedRows> {
        self.check_scope(ctx)?;
        let budget = cap(self.maximum, budget);
        let mut work = Work::new(&budget);
        let mut facts = Vec::new();
        if ctx.snapshot.valid_at.is_none() {
            evidence.historical_grants(ctx, &[]).await?.into_rows(0)?;
        }
        let mut emit = |row: &FactRecord,
                        triple: Triple,
                        valid: ValidInterval,
                        work: &mut Work<'_>|
         -> Result<()> {
            work.derive()
                .and_then(|()| work.allocate(2 * size_of::<FactRecord>()))
                .map_err(|e| self.error(e))?;
            facts.push(FactRecord {
                subject: triple.subject,
                predicate: triple.predicate,
                object: triple.object,
                valid,
                ..row.clone()
            });
            Ok(())
        };
        let goals = self.program.magic_preimages(
            Demand {
                subject: query.subject.map(EncodedValue::node),
                predicate: query.predicate,
                object: query.object,
            },
            || {
                work.visit(1)
                    .and_then(|()| work.allocate(96))
                    .map_err(|e| self.error(e))
            },
        )?;
        let slots = candidates(
            self.state.engine.source_index(),
            &self.state.engine.predicates,
            &goals,
            |triple| Source {
                triple,
                start: i64::MIN,
                id: 0,
            },
            |s| s.triple,
            &mut work,
        )
        .map_err(|e| self.error(e))?;
        for slot in slots {
            let base = self
                .state
                .engine
                .source_for(&slot)
                .ok_or_else(|| invalid("query witness", "missing source"))?;
            work.visit(1).map_err(|e| self.error(e))?;
            let triple = Triple {
                subject: base.subject,
                predicate: base.predicate,
                object: base.object,
            };
            let matches = self.matches(triple, query, &mut work)?;
            if matches.is_empty() {
                continue;
            }
            let ranges = self
                .state
                .engine
                .unquarantined_intervals(base, ctx.snapshot.valid_at, &mut work)
                .map_err(|e| self.error(e))?;
            let grants = match ctx.snapshot.valid_at {
                None => evidence
                    .historical_grants(ctx, std::slice::from_ref(base))
                    .await?
                    .into_rows(1)?
                    .remove(0),
                Some(t) => {
                    let candidates = evidence.allowed(ctx, std::slice::from_ref(base)).await?;
                    if candidates.max().is_some_and(|i| i != 0) {
                        return Err(Error::PermissionDenied);
                    }
                    if candidates.is_empty() {
                        continue;
                    }
                    vec![ValidInterval::at(t)]
                }
            };
            work.visit(grants.len())
                .and_then(|()| {
                    work.allocate(grants.len().saturating_mul(2 * size_of::<ValidInterval>()))
                })
                .map_err(|e| self.error(e))?;
            let visible = ValidInterval::intersect_unions(&ranges, &grants);
            for k in matches {
                for &valid in &visible {
                    emit(base, k, valid, &mut work)?;
                }
            }
        }
        let heads = candidates(
            &self.state.spans,
            &self.state.predicates,
            &goals,
            |k| k,
            |k| k,
            &mut work,
        )
        .map_err(|e| self.error(e))?;
        for key in &heads {
            let spans = self
                .state
                .spans
                .get(key)
                .ok_or_else(|| invalid("query witness", "missing inferred intervals"))?;
            work.visit(1).map_err(|e| self.error(e))?;
            let matches = self.matches(*key, query, &mut work)?;
            if matches.is_empty() {
                continue;
            }
            let id = self
                .state
                .id(key)
                .ok_or_else(|| invalid("inferred", "missing projection identity"))?;
            for &span in spans {
                if ctx
                    .snapshot
                    .valid_at
                    .is_some_and(|t| t.0 < span.start || span.end.is_some_and(|e| t.0 >= e))
                {
                    continue;
                }
                let coverage =
                    ValidInterval::new(TimestampNs(span.start), span.end.map(TimestampNs))?;
                for (valid, tier) in self
                    .visible_proofs(ctx, *key, coverage, evidence, &mut work)
                    .await?
                {
                    let mut row = materialization::projected(
                        self.branch.tenant,
                        id,
                        *key,
                        valid.into(),
                        ChangeKind::Insert,
                    )?
                    .fact;
                    row.handle.trust = tier;
                    for &triple in &matches {
                        emit(&row, triple, valid, &mut work)?;
                    }
                }
            }
        }
        work.visit(0).map_err(|e| self.error(e))?;
        Ok(ReasonedRows {
            facts,
            visits: work.stats.candidates,
        })
    }
}
