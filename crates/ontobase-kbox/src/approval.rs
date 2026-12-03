//! A public ticket identifies an immutable request. The matching host authority
//! is a separate process-local capability held by the trusted approval adapter.
use super::*;
use std::{collections::BTreeMap, sync::Mutex, time::Instant};

const TICKET_TTL: Duration = Duration::from_secs(300);
const MAX_PENDING: usize = 1024;

pub(super) struct Pending {
    pub ticket: ApprovalTicket,
    pub request: ActionInvocation,
    pub hash: [u8; 32],
    pub effective_taint: TrustTier,
    actor: AuthContext,
    expires: Instant,
}

#[derive(Default)]
pub(super) struct PendingActions {
    authority: ApprovalAuthority,
    entries: Mutex<BTreeMap<Arc<str>, Arc<Pending>>>,
}

impl KBox {
    /// Install this capability in the trusted approval service at composition time.
    pub fn approval_authority(&self) -> ApprovalAuthority {
        self.approvals.authority.clone()
    }

    pub(super) async fn issue_ticket(
        &self,
        req: ActionInvocation,
        ctx: &AuthContext,
        control: ActionControl,
    ) -> Result<ActionOutcome> {
        let control = control.bounded(self.limits.timeout);
        self.machine
            .until_ready(&control, async {
                let time = ctx.snapshot.valid_at.ok_or(Error::PermissionDenied)?;
                if req.input().len() > self.limits.input_bytes
                    || req.idempotency_key().is_empty()
                    || req.idempotency_key().len() > 1024
                {
                    return Err(SandboxFault::Input.into());
                }
                self.security
                    .authorize_action_effects(ctx, req.action(), &[], &[])
                    .await?;
                let head = self
                    .catalog
                    .read_manifest(&ctx.snapshot.branch, None)
                    .await?;
                if head.branch != ctx.snapshot.branch || head.commit != ctx.snapshot.commit {
                    return Err(Error::Conflict {
                        expected: ctx.snapshot.commit,
                        actual: head.commit,
                    });
                }
                let bytes = self
                    .catalog
                    .read_ontology(head.branch.tenant, head.schema)
                    .await?
                    .ok_or(SandboxFault::Module)?;
                let model = OntologyDefinition::from_bytes(&bytes).map_err(model_error)?;
                let action = model
                    .actions
                    .iter()
                    .find(|a| a.name == req.action().name.as_ref())
                    .ok_or(Error::PermissionDenied)?;
                let spec = ActionSpec {
                    name: req.action().name.clone(),
                    risk: (&action.risk).into(),
                };
                if model.epoch != head.schema.0 || spec.risk != req.action().risk {
                    return Err(Error::PermissionDenied);
                }
                let compiled = model
                    .compile(HierarchyBudget::default())
                    .map_err(model_error)?;
                let effective_taint = self
                    .precondition_taint(&req, ctx, &head, &compiled, action)
                    .await?;
                if !self.approval(&spec, effective_taint)? {
                    return Err(Error::PermissionDenied);
                }
                let hash = request_hash(
                    &req,
                    ctx,
                    time,
                    head.schema,
                    action.module_digest.ok_or(SandboxFault::Module)?,
                );
                let version = self.catalog.branch_version(&head.branch).await?;
                if version.head != head.commit
                    || version.schema != head.schema
                    || version.branch != head.branch
                {
                    return Err(Error::PermissionDenied);
                }
                let branch_identity = version.generation;
                let mut random = [0; 32];
                getrandom::fill(&mut random).map_err(|_| SandboxFault::Engine)?;
                let id: Arc<str> = blake3::Hash::from_bytes(random).to_hex().as_str().into();
                let ticket = ApprovalTicket {
                    id: id.clone(),
                    snapshot: ctx.snapshot.clone(),
                    schema: head.schema,
                    branch_identity,
                    impact: req.approval_impact().clone(),
                };
                let now = Instant::now();
                let mut entries = self
                    .approvals
                    .entries
                    .lock()
                    .map_err(|_| SandboxFault::Engine)?;
                entries.retain(|_, row| row.expires > now);
                if let Some(previous) = entries.values().find(|p| {
                    p.ticket.snapshot == ctx.snapshot
                        && p.ticket.branch_identity == branch_identity
                        && p.actor.principal == ctx.principal
                        && p.actor.namespace == ctx.namespace
                        && p.actor.policy_tags == ctx.policy_tags
                        && p.request.action().name == spec.name
                        && p.request.idempotency_key() == req.idempotency_key()
                }) {
                    if previous.hash != hash
                        || previous.ticket.impact != ticket.impact
                        || previous.effective_taint != effective_taint
                    {
                        return Err(Error::IdempotencyConflict);
                    }
                    return Ok(ActionOutcome::ApprovalPending(previous.ticket.clone()));
                }
                if entries.len() >= MAX_PENDING || entries.contains_key(&id) {
                    return Err(SandboxFault::Work.into());
                }
                entries.insert(
                    id,
                    Arc::new(Pending {
                        ticket: ticket.clone(),
                        request: req,
                        hash,
                        effective_taint,
                        actor: ctx.clone(),
                        expires: now + TICKET_TTL,
                    }),
                );
                Ok(ActionOutcome::ApprovalPending(ticket))
            })
            .await
    }

    pub async fn resume_receipted(
        &self,
        decision: &TrustedApproval,
        requester: &AuthContext,
        control: ActionControl,
    ) -> Result<ActionDecision> {
        let approver = self.approvals.authority.verify(decision)?;
        let row = self
            .approvals
            .entries
            .lock()
            .map_err(|_| SandboxFault::Engine)?
            .get(decision.ticket_id())
            .cloned()
            .ok_or(Error::PermissionDenied)?;
        if row.actor.principal != requester.principal
            || row.actor.namespace != requester.namespace
            || row.actor.policy_tags != requester.policy_tags
            || requester.snapshot.branch != row.ticket.snapshot.branch
            || requester.snapshot.valid_at != row.ticket.snapshot.valid_at
            || approver.snapshot.branch != requester.snapshot.branch
        {
            return Err(Error::PermissionDenied);
        }
        let remaining = row
            .expires
            .checked_duration_since(Instant::now())
            .ok_or(Error::PermissionDenied)?;
        let control = control.bounded(remaining.min(self.limits.timeout));
        let ctx = self
            .machine
            .until_ready(&control, async {
                let head = self
                    .catalog
                    .read_manifest(&requester.snapshot.branch, None)
                    .await?;
                if head.branch != requester.snapshot.branch
                    || head.schema != row.ticket.schema
                    || self.catalog.branch_version(&head.branch).await?.generation
                        != row.ticket.branch_identity
                {
                    return Err(Error::PermissionDenied);
                }
                let mut current = requester.clone();
                current.snapshot.commit = head.commit;
                let mut officer = approver.clone();
                officer.snapshot = current.snapshot.clone();
                self.security
                    .authorize_approval(&officer, &current, row.request.action())
                    .await?;
                self.security
                    .authorize_action_effects(&current, row.request.action(), &[], &[])
                    .await?;
                Ok(current)
            })
            .await?;
        self.execute_request(row.request.clone(), &ctx, Some(control), Some(&row))
            .await
    }
}
