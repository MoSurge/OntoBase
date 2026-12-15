//! RDF reads start from the caller's indexed namespace and policy tag sets.
//! The host authorizes facts, time intervals, and both endpoints before they
//! can enter a request's reasoning budget or supply a logical witness.
use super::*;
use ontobase_segment::{SegmentError, SegmentReader};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

fn object_node(value: EncodedValue) -> Option<NodeId> {
    NodeId::from_be_bytes(value.as_bytes().try_into().ok()?).ok()
}

fn invalid(field: &'static str) -> Error {
    Error::InvalidInput {
        field,
        reason: "inconsistent snapshot".into(),
    }
}

fn decode(e: SegmentError) -> Error {
    Error::Backend {
        operation: "RDF immutable endpoint",
        source: Box::new(e),
    }
}

fn charge(
    left: &mut usize,
    n: usize,
    epoch: CommitEpoch,
    resource: &'static str,
    cap: usize,
) -> Result<()> {
    *left = left.checked_sub(n).ok_or(Error::ReasoningBudget {
        epoch,
        rule: None,
        stratum: None,
        resource,
        limit: cap,
        used: cap.saturating_add(1),
    })?;
    Ok(())
}

struct Endpoints {
    storage: Arc<dyn StorageBackend>,
    snapshot: SnapshotView,
    checkpoint: CommitEpoch,
    segments: Vec<(Arc<UnifiedSegment>, RoaringBitmap)>,
}

impl Endpoints {
    async fn fact_visible(&self, row: &FactRecord) -> Result<bool> {
        let peer = object_node(row.object).unwrap_or(row.subject);
        let pair = [peer.min(row.subject), peer.max(row.subject)];
        let nodes = if peer == row.subject {
            &pair[..1]
        } else {
            &pair[..]
        };
        Ok(self.visible_nodes(nodes).await?.len() == nodes.len())
    }
}

async fn granted_intervals(
    security: &dyn SecurityEvaluator,
    ctx: &AuthContext,
    row: &FactRecord,
) -> Result<Vec<ValidInterval>> {
    let grants = authorized_intervals(security, ctx, std::slice::from_ref(&row.handle)).await?;
    Ok(ValidInterval::intersect_unions(&[row.valid], &grants[0]))
}
#[async_trait]
impl RdfEndpointGrants for Endpoints {
    async fn visible_nodes(&self, nodes: &[NodeId]) -> Result<BTreeSet<NodeId>> {
        if nodes.is_empty() {
            return Ok(BTreeSet::new());
        }
        if nodes.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(invalid("RDF endpoint order"));
        }
        let mut visible = BTreeSet::new();
        let readers = self
            .segments
            .iter()
            .map(|(seg, mask)| {
                SegmentReader::open(seg)
                    .map(|reader| (reader, mask))
                    .map_err(decode)
            })
            .collect::<Result<Vec<_>>>()?;
        for batch in nodes.chunks(4096) {
            let live = self
                .storage
                .rdf_node_liveness(&self.snapshot, self.checkpoint, batch)
                .await?;
            if live.len() > batch.len() || live.keys().any(|id| batch.binary_search(id).is_err()) {
                return Err(invalid("RDF endpoint liveness"));
            }
            for &node in batch {
                let mut alive = None;
                let mut allowed = true;
                for (segment, grant) in &readers {
                    if let Some(ord) = segment.ordinal(node).map_err(decode)? {
                        allowed &= grant.contains(ord.0);
                        let bit = segment.is_alive(ord).map_err(decode)?;
                        if alive.replace(bit).is_some_and(|old| old != bit) {
                            return Err(invalid("RDF endpoint bitmap"));
                        }
                    }
                }
                if allowed && live.get(&node).copied().or(alive).unwrap_or(true) {
                    visible.insert(node);
                }
            }
        }
        Ok(visible)
    }
}

pub struct RdfQuerySession {
    view: GovernanceView,
    ctx: AuthContext,
    manifest: SemanticSnapshot,
    reasoner: Arc<dyn ReasoningScheduler>,
    security: Arc<dyn SecurityEvaluator>,
    roots: RdfStatedCommit,
    endpoints: Endpoints,
    budget: Option<ReasoningBudget>,
    started: Instant,
    timeout: std::time::Duration,
}

impl QueryEngine {
    pub async fn open_rdf(
        &self,
        ctx: AuthContext,
        budget: ReasoningBudget,
    ) -> Result<RdfQuerySession> {
        self.open_rdf_with_view(ctx, budget, GovernanceView::Global)
            .await
    }
    pub async fn open_rdf_with_view(
        &self,
        ctx: AuthContext,
        budget: ReasoningBudget,
        view: GovernanceView,
    ) -> Result<RdfQuerySession> {
        tokio::runtime::Handle::try_current().map_err(|_| Error::Unsupported {
            operation: "RDF query requires a Tokio timer",
        })?;
        let started = Instant::now();
        let timeout = budget.timeout;
        tokio::time::timeout(timeout, self.open_rdf_inner(ctx, budget, started, view))
            .await
            .map_err(|_| Error::Timeout {
                operation: "open authorized RDF snapshot",
                timeout,
            })?
    }

    async fn open_rdf_inner(
        &self,
        ctx: AuthContext,
        budget: ReasoningBudget,
        started: Instant,
        view: GovernanceView,
    ) -> Result<RdfQuerySession> {
        let epoch = ctx.snapshot.commit;
        let mut left = budget;
        let security = self.protected_security.as_ref().unwrap_or(&self.security);
        security.authorize_rdf_scope(&ctx).await?;
        let evidence = self.storage.protected_evidence_v1()?;
        evidence.check_snapshot(&ctx.snapshot).await?;
        let manifest = self
            .catalog
            .read_manifest(&ctx.snapshot.branch, Some(epoch))
            .await?;
        if manifest.branch != ctx.snapshot.branch
            || manifest.commit != epoch
            || manifest.segment_checkpoint > epoch
            || manifest.segments.len() > 8
        {
            return Err(invalid("RDF manifest"));
        }
        if ctx.snapshot.valid_at.is_none() {
            security.historical_grants(&ctx, &[]).await?.into_rows(0)?;
        }
        let mut segments = Vec::new();
        for &id in manifest.segments.iter() {
            let segment = self.storage.open_segment(id).await?;
            if segment.id != id
                || SegmentReader::open(&segment)
                    .map_err(decode)?
                    .header()
                    .tenant
                    != ctx.snapshot.branch.tenant
            {
                return Err(invalid("RDF segment"));
            }
            let mask = security.allowed_ordinals(&ctx, id).await?;
            segments.push((segment, mask));
        }
        let endpoints = Endpoints {
            storage: self.storage.clone(),
            snapshot: ctx.snapshot.clone(),
            checkpoint: manifest.segment_checkpoint,
            segments,
        };
        let mut stream = self.storage.rdf_scope_candidates(&ctx).await?;
        let mut roots = RdfStatedCommit {
            native: StatedCommit {
                epoch,
                schema: manifest.schema,
                changes: Vec::new(),
            },
            members: Vec::new(),
        };
        while let Some(candidate) = stream.try_next().await? {
            let row = candidate.fact;
            if candidate.committed_at > epoch
                || row.handle.tenant != ctx.snapshot.branch.tenant
                || row.handle.kind != FactKind::Stated
                || row.handle.namespace != ctx.namespace
                || !row.handle.policy_tags.is_subset(&ctx.policy_tags)
            {
                return Err(Error::PermissionDenied);
            }
            let grants = granted_intervals(&**security, &ctx, &row).await?;
            if grants.is_empty() || !endpoints.fact_visible(&row).await? {
                continue;
            }
            let lineage = evidence
                .checked_lineage(&ctx.snapshot, &[row.handle.id])
                .await?;
            if self.protected_security.is_none() && lineage.iter().any(|proofs| !proofs.is_empty())
            {
                return Err(Error::Unsupported {
                    operation: "scoped provenance authorization",
                });
            }
            charge(
                &mut left.max_candidates,
                grants.len(),
                epoch,
                "authorized RDF roots",
                budget.max_candidates,
            )?;
            let member = self
                .storage
                .rdf_members(&ctx.snapshot, &[row.handle.id])
                .await?;
            let [member] = member.as_slice() else {
                return Err(invalid("RDF member lookup"));
            };
            if let Some(m) = member
                && (m.change.kind != ChangeKind::Insert
                    || m.change.fact.handle != row.handle
                    || m.change.fact.subject != row.subject
                    || m.change.fact.predicate != row.predicate
                    || m.change.fact.object != row.object
                    || m.change.fact.valid != row.valid
                    || m.change.fact.confidence != row.confidence
                    || m.change.fact.props_ref != row.props_ref)
            {
                return Err(invalid("RDF member identity"));
            }
            let bytes = grants
                .len()
                .saturating_mul(size_of::<RdfMemberChange>() + 128)
                .saturating_add(member.as_ref().map_or(0, |m| m.terms.len()));
            charge(
                &mut left.max_bytes,
                bytes,
                epoch,
                "authorized RDF bytes",
                budget.max_bytes,
            )?;
            for valid in grants {
                let change = FactChange {
                    kind: ChangeKind::Insert,
                    fact: FactRecord {
                        valid,
                        ..row.clone()
                    },
                };
                if let Some(member) = member {
                    roots.members.push(RdfMemberChange {
                        change,
                        terms: member.terms.clone(),
                    });
                } else {
                    roots.native.changes.push(change);
                }
            }
        }
        left.timeout = budget.timeout.saturating_sub(started.elapsed());
        Ok(RdfQuerySession {
            view,
            ctx,
            manifest,
            reasoner: self.reasoner.clone(),
            security: security.clone(),
            roots,
            endpoints,
            budget: Some(left),
            started,
            timeout: budget.timeout,
        })
    }
}

impl RdfQuerySession {
    pub fn snapshot(&self) -> &SnapshotView {
        &self.ctx.snapshot
    }

    /// Host-only allowance for the subsequent SPARQL algebra and serializer.
    pub fn remaining_budget(&self) -> Result<ReasoningBudget> {
        let budget = self.budget.ok_or(Error::PermissionDenied)?;
        Ok(ReasoningBudget {
            timeout: self.timeout.saturating_sub(self.started.elapsed()),
            ..budget
        })
    }

    /// Empty `predicates` selects the full authorized relation. Consume the
    /// remaining allowance across calls; no iterator or partial graph escapes
    /// on cancellation, timeout, malformed evidence or budget exhaustion.
    pub async fn materialize(&mut self, predicates: &BTreeSet<PredId>) -> Result<RdfQueryRows> {
        self.preview(&[], predicates).await
    }

    /// Evaluate a candidate import without writing dictionaries, facts, receipts
    /// or checkpoints. Published commit and provenance remain unchanged.
    pub async fn preview(
        &mut self,
        proposed: &[RdfMemberChange],
        predicates: &BTreeSet<PredId>,
    ) -> Result<RdfQueryRows> {
        let mut budget = self.budget.take().ok_or(Error::PermissionDenied)?;
        budget.timeout = self.timeout.saturating_sub(self.started.elapsed());
        let read = self.evaluate(proposed, predicates, budget, None);
        let (rows, remaining, _) =
            tokio::time::timeout(budget.timeout, read)
                .await
                .map_err(|_| Error::Timeout {
                    operation: "read authorized RDF snapshot",
                    timeout: self.timeout,
                })??;
        self.budget = Some(remaining);
        Ok(rows)
    }

    async fn evaluate(
        &self,
        proposed: &[RdfMemberChange],
        predicates: &BTreeSet<PredId>,
        mut budget: ReasoningBudget,
        cached: Option<Arc<dyn QueryEntailment>>,
    ) -> Result<(RdfQueryRows, ReasoningBudget, Arc<dyn QueryEntailment>)> {
        let started = Instant::now();
        let timeout = budget.timeout;
        let epoch = self.ctx.snapshot.commit;
        let cap = budget;
        let len = self
            .roots
            .members
            .len()
            .saturating_add(self.roots.native.changes.len());
        charge(
            &mut budget.max_bytes,
            len.saturating_mul(size_of::<RdfMemberChange>() + 128),
            epoch,
            "RDF input snapshot bytes",
            cap.max_bytes,
        )?;
        let mut roots = self.roots.clone();
        if !proposed.is_empty() {
            self.edit(&mut roots, proposed, &mut budget, cap).await?;
        }
        budget.timeout = timeout.saturating_sub(started.elapsed());
        let view = if let Some(hit) = cached {
            hit
        } else {
            match self.view {
                GovernanceView::AuthorizedDomain => {
                    self.reasoner
                        .pin_authorized_roots(&self.manifest, &self.ctx, roots, budget)
                        .await?
                }
                GovernanceView::Global => {
                    self.reasoner
                        .pin_global_rdf(&self.manifest, &self.ctx, roots, proposed, budget)
                        .await?
                }
                _ => {
                    return Err(Error::Unsupported {
                        operation: "RDF governance view",
                    });
                }
            }
        };
        if view.branch() != &self.manifest.branch
            || view.schema() != self.manifest.schema
            || view.epoch() != epoch
        {
            return Err(invalid("RDF reasoning view"));
        }
        budget.timeout = timeout.saturating_sub(started.elapsed());
        let (rows, left) = view
            .rdf_projection(&self.ctx, predicates, &self.endpoints, budget)
            .await?;
        Ok((rows, left, view))
    }

    pub(super) async fn native_domain(
        &self,
        cached: Option<Arc<dyn QueryEntailment>>,
    ) -> Result<(
        SemanticSnapshot,
        RdfQueryRows,
        ReasoningBudget,
        Arc<dyn QueryEntailment>,
    )> {
        let remaining = self.remaining_budget()?;
        let (rows, left, pinned) = tokio::time::timeout(
            remaining.timeout,
            self.evaluate(&[], &BTreeSet::new(), remaining, cached),
        )
        .await
        .map_err(|_| Error::Timeout {
            operation: "pin authorized query domain",
            timeout: remaining.timeout,
        })??;
        Ok((self.manifest.clone(), rows, left, pinned))
    }

    async fn edit(
        &self,
        roots: &mut RdfStatedCommit,
        proposed: &[RdfMemberChange],
        left: &mut ReasoningBudget,
        cap: ReasoningBudget,
    ) -> Result<()> {
        let epoch = self.ctx.snapshot.commit;
        let native_ids: BTreeSet<_> = roots
            .native
            .changes
            .iter()
            .map(|c| c.fact.handle.id)
            .collect();
        let mut members = BTreeMap::<FactId, Vec<RdfMemberChange>>::new();
        for m in std::mem::take(&mut roots.members) {
            members.entry(m.change.fact.handle.id).or_default().push(m);
        }
        for change in proposed {
            let row = &change.change.fact;
            if row.handle.tenant != self.ctx.snapshot.branch.tenant
                || row.handle.kind != FactKind::Stated
                || row.handle.trust != TrustTier::ExternalUntrusted
                || row.handle.namespace != self.ctx.namespace
                || !row.handle.policy_tags.is_subset(&self.ctx.policy_tags)
                || native_ids.contains(&row.handle.id)
            {
                return Err(Error::PermissionDenied);
            }
            charge(
                &mut left.max_candidates,
                1,
                epoch,
                "RDF preview changes",
                cap.max_candidates,
            )?;
            charge(
                &mut left.max_bytes,
                change
                    .terms
                    .len()
                    .saturating_add(size_of::<RdfMemberChange>()),
                epoch,
                "RDF preview bytes",
                cap.max_bytes,
            )?;
            let existing = members.remove(&row.handle.id);
            if existing.as_ref().is_some_and(|old| {
                old.iter().any(|x| {
                    x.terms != change.terms
                        || x.change.fact.subject != row.subject
                        || x.change.fact.predicate != row.predicate
                        || x.change.fact.object != row.object
                        || x.change.fact.handle != row.handle
                })
            }) {
                return Err(Error::PermissionDenied);
            }
            if change.change.kind == ChangeKind::Retract {
                if existing.is_none() {
                    return Err(Error::PermissionDenied);
                }
                continue;
            }
            let grants = granted_intervals(&*self.security, &self.ctx, row).await?;
            if grants.is_empty() {
                continue;
            }
            if !self.endpoints.fact_visible(row).await? {
                return Err(Error::PermissionDenied);
            }
            charge(
                &mut left.max_bytes,
                grants
                    .len()
                    .saturating_mul(size_of::<RdfMemberChange>() + 96),
                epoch,
                "RDF preview bytes",
                cap.max_bytes,
            )?;
            let slots = members.entry(row.handle.id).or_default();
            for valid in grants {
                let mut member = change.clone();
                member.change.fact.valid = valid;
                slots.push(member);
            }
        }
        roots.members = members.into_values().flatten().collect();
        Ok(())
    }
}
