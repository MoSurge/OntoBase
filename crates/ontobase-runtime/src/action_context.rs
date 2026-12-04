//! Host-owned evidence for one agent decision at a pinned business instant.
use crate::OntoBase;
use ontobase_metamodel::OntologyDefinition;
use ontobase_query::{
    QuerySession,
    retrieval::{RetrievalGraph, RetrievalRequest},
};
use ontobase_segment::graph::GraphBudget;
use ontobase_traits::*;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};

/// All reads exposed to this decision accumulate taint before returning data.
/// The host keeps this object across model/tool turns and consumes it on dispatch.
pub struct ActionContext<'a> {
    host: Cow<'a, OntoBase>,
    session: QuerySession,
    risks: BTreeMap<String, ActionRisk>,
    policy_timeout: Duration,
    taint: TrustTier,
    model: Arc<OntologyDefinition>,
    evidence: blake3::Hasher,
}

impl OntoBase {
    pub async fn action_context(
        &self,
        ctx: AuthContext,
        origin: TrustTier,
        graph: GraphBudget,
        reasoning: ReasoningBudget,
    ) -> Result<ActionContext<'_>> {
        if ctx.snapshot.valid_at.is_none() {
            return Err(Error::InvalidInput {
                field: "action valid_at",
                reason: "an action decision requires a business instant".into(),
            });
        }
        let started = Instant::now();
        let session = self
            .query_engine(Default::default())?
            .open(ctx, EntailmentRead::ReadMyWrites, graph, reasoning)
            .await?;
        let ctx = session.context();
        let schema = session.schema_epoch();
        let timeout = || Error::Timeout {
            operation: "pin action catalog",
            timeout: reasoning.timeout,
        };
        let bytes = tokio::time::timeout(
            reasoning.timeout.saturating_sub(started.elapsed()),
            self.catalog()
                .read_ontology(ctx.snapshot.branch.tenant, schema),
        )
        .await
        .map_err(|_| timeout())??
        .ok_or(Error::Unsupported {
            operation: "catalog action definition",
        })?;
        if bytes.len() > reasoning.max_bytes {
            return Err(Error::ReasoningBudget {
                epoch: ctx.snapshot.commit,
                stratum: None,
                rule: None,
                resource: "catalog bytes",
                used: bytes.len(),
                limit: reasoning.max_bytes,
            });
        }
        let model = OntologyDefinition::from_bytes(&bytes).map_err(|source| Error::Backend {
            operation: "read catalog action definition",
            source: Box::new(source),
        })?;
        if model.epoch != schema.0 {
            return Err(Error::PermissionDenied);
        }
        let mut risks = BTreeMap::new();
        for action in &model.actions {
            if risks
                .insert(action.name.clone(), (&action.risk).into())
                .is_some()
            {
                return Err(Error::PermissionDenied);
            }
        }
        if started.elapsed() >= reasoning.timeout {
            return Err(timeout());
        }
        Ok(ActionContext {
            host: Cow::Borrowed(self),
            session,
            risks,
            policy_timeout: reasoning.timeout,
            taint: origin,
            model: Arc::new(model),
            evidence: blake3::Hasher::new_derive_key("OntoBase approval decision evidence v1"),
        })
    }
}

impl ActionContext<'_> {
    pub(crate) fn memory_host(&self) -> &OntoBase {
        &self.host
    }
    /// Keep the pinned session and its evidence across transport requests.
    pub fn into_owned(self) -> ActionContext<'static> {
        ActionContext {
            host: Cow::Owned(self.host.into_owned()),
            session: self.session,
            risks: self.risks,
            policy_timeout: self.policy_timeout,
            taint: self.taint,
            model: self.model,
            evidence: self.evidence,
        }
    }
    pub fn model(&self) -> &OntologyDefinition {
        &self.model
    }
    pub fn context(&self) -> &AuthContext {
        self.session.context()
    }
    /// Trusted engine adapters register all disclosed evidence before publishing responses.
    pub fn include_evidence(&mut self, trust: TrustTier) {
        self.taint = self.taint.combine(trust);
    }
    pub fn taint(&self) -> TrustTier {
        self.taint
    }

    /// Commit to a disclosure in the host-owned decision transcript, including
    /// its boundaries. The digest, never the private transcript, accompanies tickets.
    pub fn bind_evidence(&mut self, bytes: &[u8]) {
        self.evidence
            .update(&(bytes.len() as u64).to_be_bytes())
            .update(bytes);
    }

    pub(crate) async fn media_proofs(
        &mut self,
        requested: &BTreeSet<(FactId, ReasoningTriple)>,
        max_visits: usize,
    ) -> Result<BTreeMap<(FactId, ReasoningTriple), Vec<FactHandle>>> {
        let roots = self.session.media_proofs(requested, max_visits).await?;
        for ((id, _), leaves) in &roots {
            self.bind_evidence(&id.to_be_bytes());
            for leaf in leaves {
                self.bind_evidence(&leaf.id.to_be_bytes());
                self.include_evidence(leaf.trust);
            }
        }
        Ok(roots)
    }

    pub async fn retrieve(&mut self, request: &RetrievalRequest) -> Result<RetrievalGraph> {
        let graph = self.session.retrieve(request).await?;
        self.bind_evidence(&graph.evidence_digest());
        self.taint = self.taint.combine(graph.trust());
        Ok(graph)
    }

    pub async fn alias_facts(&mut self, subject: NodeId) -> Result<Vec<AliasFact>> {
        let rows = self.session.alias_facts(subject).await?;
        for row in &rows {
            self.bind_evidence(&row.fact.handle.id.to_be_bytes());
            self.taint = self.taint.combine(row.trust).combine(row.fact.handle.trust);
            for link in &row.path {
                self.bind_evidence(&link.id.to_be_bytes());
                self.taint = self.taint.combine(link.trust);
            }
        }
        Ok(rows)
    }

    pub async fn explain(
        &mut self,
        goal: ReasoningTriple,
        options: ExplainOptions,
    ) -> Result<Option<SnapshotExplanation>> {
        let ctx = self.session.context();
        let explanation = self.session.explain(goal, options).await?;
        if let Some(view) = &explanation {
            if view.snapshot != ctx.snapshot {
                return Err(Error::PermissionDenied);
            }
            // Aggregates can depend on proofs omitted by Top-k. Unless all their
            // origins were disclosed, treat that aggregate as externally influenced.
            if !view.result.complete {
                self.taint = TrustTier::ExternalUntrusted;
            }
            for proof in &view.result.proofs {
                for leaf in &proof.leaves {
                    self.bind_evidence(&leaf.to_be_bytes());
                }
                self.taint = self.taint.combine(proof.trust);
            }
        }
        Ok(explanation)
    }

    /// The model supplies only the registered action name, logical key and input.
    /// The deployment supplies the origin, catalog, identity and evidence sources.
    pub async fn invoke(
        self,
        name: Arc<str>,
        key: Arc<str>,
        input: Arc<[u8]>,
    ) -> Result<ActionOutcome> {
        self.dispatch(name, key, input, None, false).await
    }

    pub async fn invoke_controlled(
        &self,
        name: Arc<str>,
        key: Arc<str>,
        input: Arc<[u8]>,
        control: ActionControl,
    ) -> Result<ActionOutcome> {
        self.dispatch(name, key, input, Some(control), false).await
    }
    pub async fn invoke_with_ticket(
        &self,
        name: Arc<str>,
        key: Arc<str>,
        input: Arc<[u8]>,
        control: ActionControl,
    ) -> Result<ActionOutcome> {
        self.dispatch(name, key, input, Some(control), true).await
    }
    /// In-process host preview. The trusted action adapter maps the same input
    /// used by KBox to a hypothetical delta. MCP clients cannot supply this mapper.
    pub async fn preview_approval(
        &self,
        name: Arc<str>,
        key: Arc<str>,
        input: Arc<[u8]>,
        control: ActionControl,
        hypothesis: impl FnOnce(&OntologyDefinition, &ActionInvocation) -> Result<SandboxRequest>,
    ) -> Result<ActionOutcome> {
        control.check()?;
        let ctx = self.context();
        let risk = *self
            .risks
            .get(name.as_ref())
            .ok_or(Error::PermissionDenied)?;
        let req = ActionInvocation::new(ActionSpec { name, risk }, key, input, self.taint, []);
        self.host
            .security()
            .authorize_action_effects(ctx, req.action(), &[], &[])
            .await?;
        if matches!(
            self.host
                .security()
                .evaluate_action_escalation(req.action(), self.taint),
            ActionGateDecision::Deny
        ) {
            return Err(Error::PermissionDenied);
        }
        let mut sandbox = hypothesis(self.model(), &req)?;
        if sandbox.goal.subject.map(|n| n.to_be_bytes()).as_ref() != req.input().first_chunk::<8>()
            || sandbox.goal.subject.is_none()
        {
            return Err(Error::PermissionDenied);
        }
        sandbox.budget.timeout = sandbox.budget.timeout.min(control.remaining());
        let preview = self
            .host
            .reasoner()
            .what_if_with_texts(ctx, sandbox, &BTreeMap::new(), self.host.security())
            .await?;
        let mut evidence = self.evidence.clone();
        for leaf in preview.leaves.keys() {
            evidence.update(&leaf.to_be_bytes());
        }
        control.check()?;
        let req = req
            .with_simulation(&preview)
            .with_evidence_digest(*evidence.finalize().as_bytes());
        self.host
            .plugins
            .action_runtime
            .request_approval(req, ctx, control)
            .await
    }
    async fn dispatch(
        &self,
        name: Arc<str>,
        key: Arc<str>,
        input: Arc<[u8]>,
        control: Option<ActionControl>,
        negotiate_ticket: bool,
    ) -> Result<ActionOutcome> {
        let ctx = self.session.context();
        let risk = *self
            .risks
            .get(name.as_ref())
            .ok_or(Error::PermissionDenied)?;
        let spec = ActionSpec { name, risk };
        tokio::time::timeout(
            self.policy_timeout,
            self.host
                .security()
                .authorize_action_effects(ctx, &spec, &[], &[]),
        )
        .await
        .map_err(|_| Error::Timeout {
            operation: "authorize action",
            timeout: self.policy_timeout,
        })??;
        let req = ActionInvocation::new(spec, key, input, self.taint, []);
        let outcome = self
            .host
            .dispatch(req.clone(), ctx, control.clone())
            .await?;
        if negotiate_ticket && outcome == ActionOutcome::ApprovalRequired {
            let req = req.with_evidence_digest(*self.evidence.finalize().as_bytes());
            return self
                .host
                .plugins
                .action_runtime
                .request_approval(req, ctx, control.ok_or(Error::PermissionDenied)?)
                .await;
        }
        Ok(outcome)
    }
}
