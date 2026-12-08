//! Build an exchange relation from a caller-owned closure. Witness changes
//! can occur inside one Boolean coverage interval, hence the proof slices.
use super::*;
use crate::program::object_node;

fn triple(row: &FactRecord) -> Triple {
    Triple {
        subject: row.subject,
        predicate: row.predicate,
        object: row.object,
    }
}

fn node_pair(key: Triple) -> impl Iterator<Item = NodeId> {
    std::iter::once(key.subject).chain(object_node(key.object))
}

fn at_slice(valid: ValidInterval, at: Option<TimestampNs>) -> Option<ValidInterval> {
    match at {
        None => Some(valid),
        Some(t) => valid.intersection(ValidInterval::at(t)),
    }
}

struct Projection<'a> {
    requested: &'a BTreeSet<PredId>,
    rewrites: BTreeMap<Triple, BTreeSet<Triple>>,
    visible: BTreeSet<NodeId>,
    rows: RdfQueryRows,
}

impl Projection<'_> {
    fn keys(&self, key: Triple) -> impl Iterator<Item = Triple> + '_ {
        self.rewrites
            .get(&key)
            .into_iter()
            .flatten()
            .copied()
            .filter(|key| {
                (self.requested.is_empty() || self.requested.contains(&key.predicate))
                    && node_pair(*key).all(|id| self.visible.contains(&id))
            })
    }
    fn emit(
        &mut self,
        row: &FactRecord,
        source: Option<(Triple, &[FactHandle])>,
        proof: Option<(&Arc<Explanation>, &Arc<[Confidence]>)>,
        work: &mut Work<'_>,
    ) -> std::result::Result<(), EngineError> {
        let mut rows = Vec::new();
        for key in self.keys(triple(row)) {
            work.visit(1)?;
            work.derive()?;
            work.allocate(2 * size_of::<FactRecord>() + size_of::<RdfProofSlice>())?;
            rows.push(key);
        }
        for key in rows {
            let logical = FactRecord {
                subject: key.subject,
                predicate: key.predicate,
                object: key.object,
                ..row.clone()
            };
            if let Some((root, path)) = source
                && key != root
            {
                work.allocate(size_of::<FactRecord>() + size_of_val(path))?;
                self.rows.rewrites.push((logical.clone(), path.to_vec()));
            }
            self.rows.closure.push(logical);
            if let Some((explanation, confidence)) = proof {
                self.rows.proofs.push(RdfProofSlice {
                    head: row.handle.id,
                    triple: key,
                    valid: row.valid,
                    explanation: explanation.clone(),
                    confidence: confidence.clone(),
                });
            }
        }
        Ok(())
    }
}

impl Pinned {
    pub(super) async fn project_rdf(
        &self,
        ctx: &AuthContext,
        requested: &BTreeSet<PredId>,
        endpoints: &dyn RdfEndpointGrants,
        budget: Budget,
    ) -> Result<(RdfQueryRows, Budget)> {
        self.check_scope(ctx)?;
        if self.scope.is_none() {
            return Err(Error::PermissionDenied);
        }
        let budget = cap(self.maximum, budget);
        let mut work = Work::new(&budget);
        let fail = |e| self.error(e);
        let engine = &self.state.engine;
        let mut rewrites = BTreeMap::new();
        let mut nodes = BTreeSet::new();
        let mut aliases = BTreeSet::new();
        let mut grants = BTreeMap::new();
        let at = ctx.snapshot.valid_at;
        for (&source, row) in engine.source_index() {
            work.visit(1)
                .and_then(|()| work.allocate(size_of::<Source>() + 256))
                .map_err(fail)?;
            let spans = match &self.grants {
                None => vec![row.valid],
                Some(visible) => visible
                    .get(&(row.handle.id, source.triple))
                    .map_or_else(Vec::new, |ranges| {
                        ValidInterval::intersect_unions(&[row.valid], ranges)
                    }),
            };
            if spans.is_empty() {
                continue;
            }
            grants.insert(source, spans);
            if self.program.same_as() == Some(row.predicate) {
                aliases.extend(node_pair(source.triple));
            }
        }
        // All rule heads, not merely selected predicates, can occur inside an
        // output proof. Check endpoint masks for intermediate heads as well.
        for key in grants
            .keys()
            .map(|s| s.triple)
            .chain(self.state.spans.keys().copied())
        {
            work.visit(1).map_err(fail)?;
            if let std::collections::btree_map::Entry::Vacant(entry) = rewrites.entry(key) {
                let logical = self
                    .program
                    .try_rewrite(&key, || {
                        work.visit(1)?;
                        work.allocate(256)
                    })
                    .map_err(fail)?;
                nodes.extend(logical.iter().copied().flat_map(node_pair));
                entry.insert(logical);
            }
        }
        work.allocate(nodes.len().saturating_mul(size_of::<NodeId>() + 64))
            .map_err(fail)?;
        let visible = endpoints
            .visible_nodes(&nodes.iter().copied().collect::<Vec<_>>())
            .await?;
        if !visible.is_subset(&nodes) {
            return Err(Error::PermissionDenied);
        }
        let mut out = Projection {
            requested,
            rewrites,
            visible,
            rows: RdfQueryRows::default(),
        };
        for (&slot, row) in engine.source_index() {
            let Some(allowed) = grants.get(&slot) else {
                continue;
            };
            if !node_pair(slot.triple).all(|n| out.visible.contains(&n)) {
                continue;
            }
            let governed = engine
                .unquarantined_intervals(row, at, &mut work)
                .map_err(fail)?;
            for valid in ValidInterval::intersect_unions(allowed, &governed) {
                let Some(valid) = at_slice(valid, at) else {
                    continue;
                };
                work.allocate(size_of::<FactRecord>() + 128).map_err(fail)?;
                let row = FactRecord {
                    valid,
                    ..row.as_ref().clone()
                };
                if let Some(terms) = engine.member_terms(&slot) {
                    out.rows.terms.insert(row.handle.id, terms.clone());
                }
                out.emit(&row, Some((slot.triple, &[])), None, &mut work)
                    .map_err(fail)?;
                out.rows.stated.push(row);
            }
        }
        for subject in aliases {
            if !out.visible.contains(&subject) {
                continue;
            }
            let linked = match at {
                Some(t) => engine.alias_at(
                    subject,
                    t.0,
                    |row| {
                        grants
                            .get(&Source::from(row))
                            .is_some_and(|spans| spans.iter().any(|span| span.contains(t)))
                    },
                    &mut work,
                ),
                None => engine.alias_history(subject, &grants, &mut work),
            }
            .map_err(fail)?;
            for mut alias in linked {
                if alias.path.is_empty() {
                    continue;
                }
                let Some(valid) = at_slice(alias.fact.valid, at) else {
                    continue;
                };
                alias.fact.valid = valid;
                let row = FactRecord {
                    subject,
                    handle: FactHandle {
                        trust: alias.trust,
                        ..alias.fact.handle.clone()
                    },
                    ..alias.fact.clone()
                };
                // A new alias subject may also have inverse or hierarchy preimages.
                let logical = self
                    .program
                    .try_rewrite(&triple(&row), || {
                        work.visit(1)?;
                        work.allocate(256)
                    })
                    .map_err(fail)?;
                out.rewrites.insert(triple(&row), logical);
                out.emit(
                    &row,
                    Some((triple(&alias.fact), &alias.path)),
                    None,
                    &mut work,
                )
                .map_err(fail)?;
                out.rows.aliases.push((subject, alias));
            }
        }
        let options = ExplainOptions {
            top_k: usize::MAX,
            ..Default::default()
        };
        for (&key, spans) in &self.state.spans {
            if out.keys(key).next().is_none() {
                continue;
            }
            let id = self
                .state
                .id(&key)
                .ok_or_else(|| invalid("RDF projection", "missing head"))?;
            for &span in spans {
                let valid = ValidInterval::new(TimestampNs(span.start), span.end.map(TimestampNs))?;
                let Some(valid) = at_slice(valid, at) else {
                    continue;
                };
                let mut cuts = BTreeSet::new();
                for t in engine.change_times(valid.into()) {
                    work.visit(1)
                        .and_then(|()| work.allocate(48))
                        .map_err(fail)?;
                    cuts.insert(t);
                }
                if self.grants.is_some() {
                    for interval in grants.values().flatten() {
                        work.visit(1).map_err(fail)?;
                        for t in [Some(interval.start()), interval.end()]
                            .into_iter()
                            .flatten()
                        {
                            if valid.contains(t) && cuts.insert(t.0) {
                                work.allocate(48).map_err(fail)?;
                            }
                        }
                    }
                }
                let mut times = cuts.into_iter().peekable();
                while let Some(start) = times.next() {
                    work.visit(1).map_err(fail)?;
                    let valid = ValidInterval::new(
                        TimestampNs(start),
                        times.peek().copied().map(TimestampNs).or(valid.end()),
                    )?;
                    let visible_head =
                        |head: Triple| Ok(node_pair(head).all(|id| out.visible.contains(&id)));
                    let Some(proof) = engine
                        .explain_with_work(
                            key,
                            valid.start(),
                            |s, _| {
                                grants.get(&s).is_some_and(|values| {
                                    values.iter().any(|v| v.contains(valid.start()))
                                })
                            },
                            &options,
                            Some(&visible_head),
                            &mut work,
                        )
                        .map_err(fail)?
                    else {
                        continue;
                    };
                    let confidence = proof.scores.viterbi.rounded_confidence().map_err(fail)?;
                    let proof_confidence: Arc<[Confidence]> = proof
                        .proofs
                        .iter()
                        .map(|p| p.scores.viterbi.rounded_confidence())
                        .collect::<std::result::Result<_, _>>()
                        .map_err(fail)?;
                    let trust = proof
                        .proofs
                        .iter()
                        .map(|p| p.trust)
                        .reduce(TrustTier::combine)
                        .ok_or_else(|| invalid("RDF projection", "missing witness"))?;
                    let mut proof = crate::explain::plugin_result(proof);
                    if self.grants.is_some() {
                        for p in &mut proof.proofs {
                            trim_evidence(Arc::make_mut(&mut p.tree), valid, &mut work)
                                .map_err(fail)?;
                        }
                    }
                    let proof = Arc::new(proof);
                    let mut row = materialization::projected(
                        ctx.snapshot.branch.tenant,
                        id,
                        key,
                        valid.into(),
                        ChangeKind::Insert,
                    )?
                    .fact;
                    row.confidence = confidence;
                    row.handle.trust = trust;
                    out.emit(&row, None, Some((&proof, &proof_confidence)), &mut work)
                        .map_err(fail)?;
                }
            }
        }
        work.visit(0).map_err(fail)?;
        Ok((out.rows, work.remaining()))
    }
}

// A global proof may contain longer physical intervals than the caller's
// certificate. Public proof nodes and leaves describe only the proven slice.
fn trim_evidence(
    node: &mut ProofNode,
    valid: ValidInterval,
    work: &mut Work<'_>,
) -> std::result::Result<(), EngineError> {
    work.visit(1)?;
    node.valid = valid;
    for premise in &mut node.premises {
        match premise {
            Evidence::Stated(row) => {
                work.allocate(size_of::<FactRecord>())?;
                Arc::make_mut(row).valid = valid;
            }
            Evidence::Inferred(child) => {
                work.allocate(size_of::<ProofNode>())?;
                trim_evidence(Arc::make_mut(child), valid, work)?;
            }
        }
    }
    Ok(())
}
