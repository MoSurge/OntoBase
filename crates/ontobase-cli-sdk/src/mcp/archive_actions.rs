//! Process-local host approval of persistent archive management actions.
use super::{CallCancel, Caller, TTL};
use crate::{
    archive::{Archives, Operation},
    invalid,
};
use ontobase_runtime::OntoBase;
use ontobase_traits::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::Mutex as AsyncMutex;

#[derive(Clone, PartialEq, Eq)]
enum Command {
    Rdf(super::RdfImport),
    Export,
    Restore {
        handle: String,
        key: String,
        root: [u8; 32],
    },
}
impl Command {
    fn spec(&self) -> ActionSpec {
        ActionSpec {
            name: match self {
                Self::Export => "export_lake",
                Self::Rdf(_) => "import_rdf",
                Self::Restore { .. } => "import_bundle",
            }
            .into(),
            risk: ActionRisk::HitlApprovalRequired,
        }
    }
    async fn authorize(&self, host: &OntoBase, ctx: &AuthContext) -> Result<()> {
        match self {
            Self::Rdf(_) => {
                host.security()
                    .authorize_action_effects(ctx, &self.spec(), &[], &[])
                    .await
            }
            Self::Export => {
                host.security()
                    .authorize_catalog(ctx, &ctx.snapshot.branch, CatalogPermission::PublishLake)
                    .await
            }
            Self::Restore { .. } => {
                host.security()
                    .authorize_bundle(ctx, BundlePermission::Restore)
                    .await
            }
        }
    }
    fn operation(&self) -> Result<Operation> {
        Ok(match self {
            Self::Rdf(_) => {
                return Err(Error::Unsupported {
                    operation: "RDF is a distinct action",
                });
            }
            Self::Export => Operation::ExportLake {},
            Self::Restore { handle, key, .. } => Operation::ImportBundle {
                handle: handle.clone(),
                key: key.clone(),
            },
        })
    }
    fn gate(&self, host: &OntoBase) -> Result<()> {
        let spec = self.spec();
        let t = TrustTier::ExternalUntrusted;
        match host
            .security()
            .evaluate_action_escalation(&spec, t)
            .enforce(spec.risk, t)
        {
            ActionGateDecision::HitlApprovalRequired => Ok(()),
            _ => Err(Error::PermissionDenied),
        }
    }
}
struct Request {
    caller: Caller,
    ctx: AuthContext,
    version: BranchVersion,
    command: Command,
    expires: Instant,
}
struct Ticket {
    request: Arc<Request>,
    key: String,
    state: AsyncMutex<Execution>,
}
#[derive(Default)]
struct Execution {
    started: bool,
    receipt: Option<Value>,
}
#[derive(Default)]
struct Entries {
    handles: BTreeMap<String, Arc<Request>>,
    tickets: BTreeMap<String, Arc<Ticket>>,
}
impl Entries {
    fn expire(&mut self, now: Instant) {
        self.handles.retain(|_, r| r.expires > now);
        self.tickets.retain(|_, r| r.request.expires > now);
    }
}
#[derive(Default)]
pub(super) struct AdminActions {
    issuer: ApprovalAuthority,
    entries: Mutex<Entries>,
}
pub(super) fn random_id() -> Result<String> {
    let mut b = [0; 32];
    getrandom::fill(&mut b).map_err(|_| invalid("archive action", "host entropy unavailable"))?;
    Ok(blake3::Hash::from_bytes(b).to_hex().to_string())
}
impl AdminActions {
    pub(super) fn authority(&self) -> ApprovalAuthority {
        self.issuer.clone()
    }
    pub(super) async fn issue(
        &self,
        host: &OntoBase,
        archives: &Archives,
        caller: &Caller,
        ctx: &AuthContext,
        operation: Operation,
    ) -> Result<Value> {
        if caller.tenant != ctx.snapshot.branch.tenant
            || caller.principal != ctx.principal
            || caller.namespace != ctx.namespace
            || caller.policy_tags != ctx.policy_tags
            || ctx.snapshot.valid_at.is_some()
        {
            return Err(Error::PermissionDenied);
        }
        let command = match operation {
            Operation::ExportLake {} => Command::Export,
            Operation::ImportBundle { handle, key } if !key.is_empty() && key.len() <= 256 => {
                let root = archives.validate_restore_handle(host, ctx, &handle).await?;
                Command::Restore { handle, key, root }
            }
            _ => {
                return Err(invalid(
                    "archive action",
                    "expected a publish or restore operation",
                ));
            }
        };
        self.register(host, caller, ctx, command).await
    }
    pub(super) async fn issue_rdf(
        &self,
        host: &OntoBase,
        caller: &Caller,
        ctx: &AuthContext,
        input: super::RdfImport,
    ) -> Result<Value> {
        input.validate()?;
        self.register(host, caller, ctx, Command::Rdf(input)).await
    }
    async fn register(
        &self,
        host: &OntoBase,
        caller: &Caller,
        ctx: &AuthContext,
        command: Command,
    ) -> Result<Value> {
        if caller.tenant != ctx.snapshot.branch.tenant
            || caller.principal != ctx.principal
            || caller.namespace != ctx.namespace
            || caller.policy_tags != ctx.policy_tags
        {
            return Err(Error::PermissionDenied);
        }
        command.authorize(host, ctx).await?;
        command.gate(host)?;
        let version = host.catalog().branch_version(&ctx.snapshot.branch).await?;
        if version.branch != ctx.snapshot.branch || version.head != ctx.snapshot.commit {
            return Err(Error::Fenced);
        }
        let now = Instant::now();
        let mut entries = self.entries.lock().map_err(|_| Error::Fenced)?;
        entries.expire(now);
        if let Some((handle, _)) = entries.handles.iter().find(|(_, r)| {
            r.caller == *caller
                && r.ctx.snapshot.valid_at == ctx.snapshot.valid_at
                && r.version == version
                && r.command == command
        }) {
            return Ok(json!({"artifact_handle":handle}));
        }
        if entries.handles.len() >= 256 {
            return Err(invalid("archive action", "request capacity exhausted"));
        }
        if let Command::Rdf(input) = &command {
            let retained = entries
                .handles
                .values()
                .filter_map(|r| match &r.command {
                    Command::Rdf(i) => Some(i.bytes.len()),
                    _ => None,
                })
                .sum::<usize>();
            if retained.saturating_add(input.bytes.len()) > 32 << 20 {
                return Err(invalid("RDF action", "staged byte budget exhausted"));
            }
        }
        let id = random_id()?;
        if entries.handles.contains_key(&id) {
            return Err(Error::Fenced);
        }
        entries.handles.insert(
            id.clone(),
            Arc::new(Request {
                caller: caller.clone(),
                ctx: ctx.clone(),
                version,
                command,
                expires: now + TTL,
            }),
        );
        Ok(json!({"artifact_handle":id}))
    }
    pub(super) async fn invoke(
        &self,
        host: &OntoBase,
        caller: &Caller,
        args: &Value,
        cancel: &CallCancel,
    ) -> Result<Value> {
        let text = |key: &str| args[key].as_str().ok_or(Error::PermissionDenied);
        let handle = text("artifact_handle")?;
        let action = text("action")?;
        let key = text("idempotency_key")?;
        if key.is_empty() || key.len() > 256 {
            return Err(invalid("idempotency_key", "expected 1..=256 bytes"));
        }
        let r = self
            .entries
            .lock()
            .map_err(|_| Error::Fenced)?
            .handles
            .get(handle)
            .filter(|r| r.expires > Instant::now() && r.caller == *caller)
            .cloned()
            .ok_or(Error::PermissionDenied)?;
        if action != r.command.spec().name.as_ref()
            || matches!(&r.command,Command::Rdf(input) if input.key != key)
            || matches!(&r.command,Command::Restore{key:original,..} if original!=key)
        {
            return Err(Error::PermissionDenied);
        }
        cancel.read(r.command.authorize(host, &r.ctx)).await?;
        r.command.gate(host)?;
        if cancel
            .read(host.catalog().branch_version(&r.ctx.snapshot.branch))
            .await?
            != r.version
        {
            return Err(Error::Fenced);
        }
        let mut result = json!({"status":"hitl_approval_required"});
        if args["approval_ticket"] != true {
            return Ok(result);
        }
        let mut entries = self.entries.lock().map_err(|_| Error::Fenced)?;
        let now = Instant::now();
        entries.expire(now);
        if r.expires <= now {
            return Err(Error::PermissionDenied);
        }
        let mut id = None;
        for (k, t) in &entries.tickets {
            let same_request = Arc::ptr_eq(&t.request, &r);
            let same_key =
                t.key == key && t.request.caller == r.caller && t.request.version == r.version;
            if same_request != same_key {
                return Err(invalid(
                    "idempotency_key",
                    "bound to a different archive request",
                ));
            }
            if same_request {
                id = Some(k.clone());
                break;
            }
        }
        let id = match id {
            Some(k) => k,
            None => {
                if entries.tickets.len() >= 256 {
                    return Err(invalid("approval ticket", "ticket capacity exhausted"));
                }
                let id = random_id()?;
                if entries.tickets.contains_key(&id) {
                    return Err(Error::Fenced);
                }
                entries.tickets.insert(
                    id.clone(),
                    Arc::new(Ticket {
                        request: r.clone(),
                        key: key.to_owned(),
                        state: AsyncMutex::default(),
                    }),
                );
                id
            }
        };
        result["ticket"] = json!({"id":id,"impact":"not_simulated","branch":r.version.branch.name.as_ref(),"branch_identity":r.version.generation.to_string(),
            "commit":r.version.head.0.to_string(),"schema":r.version.schema.0.to_string(),"valid_at_ns":r.ctx.snapshot.valid_at.map(|v|v.0.to_string())});
        Ok(result)
    }
    pub(super) async fn resume(
        &self,
        host: &OntoBase,
        archives: &Archives,
        db: Option<&crate::Embedded>,
        trusted: &TrustedApproval,
        control: &ActionControl,
    ) -> Result<Value> {
        let officer = self.issuer.verify(trusted)?;
        let ticket = self
            .entries
            .lock()
            .map_err(|_| Error::Fenced)?
            .tickets
            .get(trusted.ticket_id())
            .cloned()
            .ok_or(Error::PermissionDenied)?;
        let r = &ticket.request;
        if officer.snapshot.branch != r.version.branch {
            return Err(Error::PermissionDenied);
        }
        let ttl = r
            .expires
            .checked_duration_since(Instant::now())
            .ok_or(Error::PermissionDenied)?;
        let bounded = control.bounded(ttl);
        let mut exec = tokio::time::timeout(bounded.remaining(), ticket.state.lock())
            .await
            .map_err(|_| Error::Timeout {
                operation: "archive approval",
                timeout: ttl,
            })?;
        bounded.check()?;
        let now = host.catalog().branch_version(&r.version.branch).await?;
        if now.branch != r.version.branch || now.generation != r.version.generation {
            return Err(Error::Fenced);
        }
        let mut actor = r.ctx.clone();
        actor.snapshot.commit = now.head;
        let mut current_officer = officer.clone();
        current_officer.snapshot = actor.snapshot.clone();
        host.security()
            .authorize_approval(&current_officer, &actor, &r.command.spec())
            .await?;
        r.command.authorize(host, &actor).await?;
        r.command.gate(host)?;
        bounded.check()?;
        if let Command::Rdf(input) = &r.command {
            let db = db
                .filter(|db| std::ptr::eq(host, db.host().as_ref()))
                .ok_or(Error::Fenced)?;
            if now != r.version && !exec.started {
                return Err(Error::Fenced);
            }
            let cancel = CallCancel {
                control: bounded.clone(),
                signal: tokio::sync::watch::channel(false).0,
            };
            exec.started = true;
            let receipt = crate::interop::import_rdf(
                db,
                &r.ctx,
                input.format,
                &input.bytes,
                input.base.as_deref(),
                &input.key,
                &cancel,
            )
            .await
            .map_err(super::w3c::domain_error)?;
            return Ok(crate::binding::rdf_receipt(receipt));
        }
        if let Some(value) = &exec.receipt {
            if matches!(r.command, Command::Export) {
                let current = bound_receipt(host.inspect_lake(&r.ctx).await?, &r.version)?;
                bounded.check()?;
                if &current != value {
                    return Err(Error::Fenced);
                }
            }
            return Ok(value.clone());
        }
        let mut op = r.command.operation()?;
        if now != r.version {
            if !exec.started {
                return Err(Error::Fenced);
            }
            // Once execution was admitted, a retry may recover a durable receipt. The restore
            // backend checks the original CAS before any fresh write. Lake lookup is read-only.
            if matches!(r.command, Command::Export) {
                op = Operation::InspectLake {};
            }
        } else if let Command::Restore { handle, root, .. } = &r.command
            && archives
                .validate_restore_handle(host, &r.ctx, handle)
                .await?
                != *root
        {
            return Err(Error::Fenced);
        }
        bounded.check()?;
        exec.started = true;
        let value = match op {
            Operation::ExportLake {} => {
                archives
                    .run_bound_lake(host, &r.ctx, &r.version, &bounded)
                    .await?
            }
            Operation::InspectLake {} => {
                bound_receipt(host.inspect_lake(&r.ctx).await?, &r.version)?
            }
            op => archives.run(host, &r.ctx, op, &bounded).await?,
        };
        exec.receipt = Some(value.clone());
        Ok(value)
    }
}
/// Verify after the asynchronous read, so a replacement branch with the same E cannot
/// supply a different generation's receipt between the initial fence and the lookup.
fn bound_receipt(published: LakePublication, expected: &BranchVersion) -> Result<Value> {
    if &published.source != expected {
        return Err(Error::Fenced);
    }
    Ok(crate::archive::lake_receipt(published))
}
#[cfg(test)]
mod tests {
    use super::*;
    use ontobase_traits::{BranchName, CommitEpoch, SchemaEpoch, SnapshotView, TenantId};
    #[test]
    fn reread_receipt_is_fenced_after_branch_replacement_at_the_same_epoch() {
        let v = BranchVersion {
            branch: BranchName {
                tenant: TenantId(7),
                name: "main".into(),
            },
            generation: 1,
            head: CommitEpoch(5),
            schema: SchemaEpoch(2),
        };
        let mut replacement = v.clone();
        replacement.generation = 2;
        let response = LakePublication {
            source: replacement,
            snapshots: LakeSnapshots {
                objects: 1,
                stated_facts: 2,
                inferred_facts: 3,
            },
            root: [1; 32],
        };
        assert!(matches!(bound_receipt(response, &v), Err(Error::Fenced)));
    }
    #[test]
    fn ticket_and_handle_expire_together_at_half_open_ttl() {
        let caller = Caller::external(TenantId(8), "manager", "archive", Default::default());
        let branch = BranchName {
            tenant: caller.tenant,
            name: "main".into(),
        };
        let ctx = AuthContext {
            principal: caller.principal.clone(),
            namespace: caller.namespace.clone(),
            policy_tags: caller.policy_tags.clone(),
            snapshot: SnapshotView {
                branch: branch.clone(),
                commit: CommitEpoch(1),
                valid_at: None,
            },
        };
        let version = BranchVersion {
            branch,
            generation: 1,
            head: CommitEpoch(1),
            schema: SchemaEpoch(1),
        };
        let now = Instant::now();
        let r = Arc::new(Request {
            ctx,
            version,
            command: Command::Export,
            caller,
            expires: now + TTL,
        });
        let t = Arc::new(Ticket {
            request: r.clone(),
            key: "first".into(),
            state: Default::default(),
        });
        let mut registry = Entries::default();
        registry.handles.insert("handle".into(), r);
        registry.tickets.insert("ticket".into(), t);
        registry.expire(now + TTL - std::time::Duration::from_nanos(1));
        assert_eq!((registry.handles.len(), registry.tickets.len()), (1, 1));
        registry.expire(now + TTL);
        assert!(registry.handles.is_empty() && registry.tickets.is_empty());
    }
}
