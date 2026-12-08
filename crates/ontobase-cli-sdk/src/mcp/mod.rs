//! Shared, authenticated MCP tool dispatcher for network and embedded clients.
mod archive_actions;
mod rpc;
mod sandbox;
mod schema;
#[cfg(test)]
mod tests;
mod tools;
mod transport;
mod w3c;
pub use schema::VERSION;
pub use transport::{serve_http, serve_stdio};
pub use w3c::RdfImport;

use crate::invalid;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::future::{Either, select};
use ontobase_runtime::{ActionContext, OntoBase};
use ontobase_segment::graph::GraphBudget;
use ontobase_traits::*;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, watch};

const TTL: Duration = Duration::from_secs(300);
const MAX_CONTEXTS: usize = 512;
const MAX_HOST_EVENTS: usize = 65536;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
pub(super) const GRAPH: GraphBudget = GraphBudget {
    max_segments: 8,
    max_nodes: 16384,
    max_edges: 65536,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub tenant: TenantId,
    pub principal: Arc<str>,
    pub namespace: Arc<str>,
    pub policy_tags: PolicyTagSet,
    origin: TrustTier,
    event: Option<[u8; 32]>,
}
impl Caller {
    fn transport(mut self) -> Self {
        self.event = None;
        self.origin = TrustTier::ExternalUntrusted;
        self
    }
    pub fn external(
        tenant: TenantId,
        principal: impl Into<Arc<str>>,
        namespace: impl Into<Arc<str>>,
        policy_tags: PolicyTagSet,
    ) -> Self {
        Self {
            tenant,
            principal: principal.into(),
            namespace: namespace.into(),
            policy_tags,
            origin: TrustTier::ExternalUntrusted,
            event: None,
        }
    }
    /// Only an independent, trusted host event may attest the input provenance.
    /// Transports never decode the event or origin from a tool request.
    pub fn from_host_event(
        tenant: TenantId,
        principal: impl Into<Arc<str>>,
        namespace: impl Into<Arc<str>>,
        policy_tags: PolicyTagSet,
        event_id: [u8; 32],
        origin: TrustTier,
    ) -> Self {
        Self {
            tenant,
            principal: principal.into(),
            namespace: namespace.into(),
            policy_tags,
            origin,
            event: Some(event_id),
        }
    }
}
#[derive(Clone)]
pub struct CallCancel {
    control: ActionControl,
    signal: watch::Sender<bool>,
}
impl Default for CallCancel {
    fn default() -> Self {
        Self {
            control: ActionControl::new(REQUEST_TIMEOUT),
            signal: watch::channel(false).0,
        }
    }
}
impl CallCancel {
    pub(crate) fn write_control(&self) -> ActionControl {
        self.control.clone()
    }
    pub fn cancel(&self) {
        self.control.cancel();
        self.signal.send_replace(true);
    }
    pub fn is_cancelled(&self) -> bool {
        *self.signal.borrow()
    }
    pub async fn read<T>(&self, task: impl Future<Output = Result<T>>) -> Result<T> {
        self.control.check()?;
        let mut rx = self.signal.subscribe();
        let wait = async move {
            let _ = rx.wait_for(|v| *v).await;
        };
        match tokio::time::timeout(
            self.control.remaining(),
            select(Box::pin(task), Box::pin(wait)),
        )
        .await
        {
            Ok(Either::Left((value, _))) => value,
            Ok(Either::Right(_)) => Err(Error::Cancelled {
                operation: "tool call",
            }),
            Err(_) => Err(Error::Timeout {
                operation: "tool call",
                timeout: REQUEST_TIMEOUT,
            }),
        }
    }
}

struct Decision {
    ctx: ActionContext<'static>,
    dispatch: Option<(String, [u8; 32])>,
}
struct Entry {
    caller: Caller,
    expires: Instant,
    snapshot: SnapshotView,
    decision: Mutex<Decision>,
}
#[derive(Default)]
struct Registry {
    active: BTreeMap<String, Arc<Entry>>,
    // Exact single-use attestations survive expiration and explicit close.
    // At capacity only new trusted attestations fail; nothing is evicted.
    admitted_events: BTreeSet<[u8; 32]>,
}
pub struct DecisionService {
    host: Arc<OntoBase>,
    decisions: Mutex<Registry>,
    ttl: Duration,
    archive_branch: Option<BranchName>,
    archives: crate::archive::Archives,
    admin_actions: archive_actions::AdminActions,
    memory: Option<(BranchName, Arc<crate::memory_api::MemoryOperations>)>,
    w3c: Option<w3c::Access>,
}
impl DecisionService {
    async fn extract(
        &self,
        caller: &Caller,
        id: &str,
        input: crate::extraction::Input,
        cancel: &CallCancel,
    ) -> Result<Value> {
        let entry = self.entry(caller, id).await?;
        let mut state = cancel
            .read(async { Ok(entry.decision.lock().await) })
            .await?;
        if entry.expires <= Instant::now() || state.dispatch.is_some() {
            return Err(Error::PermissionDenied);
        }
        state.ctx.include_evidence(TrustTier::ExternalUntrusted);
        state.ctx.bind_evidence(input.document.as_bytes());
        crate::extraction::submit(
            &self.host,
            state.ctx.context(),
            input,
            cancel.write_control(),
        )
        .await
    }
    async fn read_grammar(&self, caller: &Caller, uri: &str) -> Result<Value> {
        let mut path = uri
            .strip_prefix("ontobase://grammar/")
            .filter(|s| s.len() <= 512)
            .ok_or(Error::PermissionDenied)?
            .split('/');
        let branch = path
            .next()
            .and_then(|s| URL_SAFE_NO_PAD.decode(s).ok())
            .and_then(|b| String::from_utf8(b).ok())
            .filter(|s| !s.is_empty() && s.len() <= 255)
            .ok_or(Error::PermissionDenied)?;
        let commit = path
            .next()
            .and_then(|v| v.parse().ok())
            .map(CommitEpoch)
            .ok_or(Error::PermissionDenied)?;
        let instant = path
            .next()
            .and_then(|v| v.parse().ok())
            .map(TimestampNs)
            .ok_or(Error::PermissionDenied)?;
        let class = path.next().ok_or(Error::PermissionDenied)?;
        let dialect = path.next().ok_or(Error::PermissionDenied)?;
        if path.next().is_some() {
            return Err(Error::PermissionDenied);
        }
        let ctx = AuthContext {
            principal: caller.principal.clone(),
            namespace: caller.namespace.clone(),
            policy_tags: caller.policy_tags.clone(),
            snapshot: SnapshotView {
                branch: BranchName {
                    tenant: caller.tenant,
                    name: branch.into(),
                },
                commit,
                valid_at: Some(instant),
            },
        };
        crate::extraction::grammar(&self.host, &ctx, class, dialect).await
    }
    pub fn new(host: Arc<OntoBase>) -> Self {
        Self {
            host,
            decisions: Mutex::default(),
            ttl: TTL,
            archive_branch: None,
            archives: Default::default(),
            admin_actions: Default::default(),
            memory: None,
            w3c: None,
        }
    }
    /// Bind archive operations to a branch selected by the server operator.
    pub fn with_archive_branch(mut self, branch: BranchName) -> Self {
        self.archive_branch = Some(branch);
        self
    }
    /// Bind the read-only W3C extension to the server's own host and branch.
    pub fn with_w3c(mut self, db: Arc<crate::Embedded>) -> Result<Self> {
        if !Arc::ptr_eq(&self.host, &db.host()) {
            return Err(Error::PermissionDenied);
        }
        self.w3c = Some(w3c::Access::new(db));
        Ok(self)
    }
    /// Only the trusted embedding may stage bytes and ask for an import approval.
    /// The transports accept the resulting capability through onto_invoke_action.
    pub async fn offer_rdf_import(
        &self,
        caller: &Caller,
        ctx: &AuthContext,
        input: RdfImport,
    ) -> Result<Value> {
        let access = self.w3c.as_ref().ok_or(Error::Unsupported {
            operation: "W3C host",
        })?;
        if ctx.snapshot.branch != *access.db.branch() || !Arc::ptr_eq(&self.host, &access.db.host())
        {
            return Err(Error::PermissionDenied);
        }
        self.admin_actions
            .issue_rdf(&self.host, caller, ctx, input)
            .await
    }
    /// Capability for the trusted host approval adapter. Never serialized on either transport.
    pub fn archive_approval_authority(&self) -> ApprovalAuthority {
        self.admin_actions.authority()
    }
    pub async fn resume_archive_approved(
        &self,
        decision: &TrustedApproval,
        control: &ActionControl,
    ) -> Result<Value> {
        self.admin_actions
            .resume(
                &self.host,
                &self.archives,
                self.w3c.as_ref().map(|access| access.db.as_ref()),
                decision,
                control,
            )
            .await
    }
    pub fn with_memory(
        mut self,
        branch: BranchName,
        memory: Arc<crate::memory_api::MemoryOperations>,
    ) -> Self {
        self.memory = Some((branch, memory));
        self
    }
    fn budget() -> ReasoningBudget {
        ReasoningBudget {
            max_candidates: 262144,
            max_bytes: 32 << 20,
            max_derived: 65536,
            max_depth: 64,
            timeout: REQUEST_TIMEOUT,
        }
    }
    pub async fn start(
        &self,
        caller: &Caller,
        branch: &str,
        commit: Option<CommitEpoch>,
        valid_at: TimestampNs,
        cancel: &CallCancel,
    ) -> Result<String> {
        self.open(caller, branch, commit, valid_at, cancel)
            .await
            .map(|(id, _)| id)
    }
    async fn open(
        &self,
        caller: &Caller,
        branch: &str,
        commit: Option<CommitEpoch>,
        valid_at: TimestampNs,
        cancel: &CallCancel,
    ) -> Result<(String, bool)> {
        if branch.is_empty()
            || branch.len() > 255
            || caller.principal.is_empty()
            || caller.namespace.is_empty()
        {
            return Err(Error::PermissionDenied);
        }
        let branch = BranchName {
            tenant: caller.tenant,
            name: Arc::from(branch),
        };
        let manifest = cancel
            .read(self.host.catalog().read_manifest(&branch, commit))
            .await?;
        if manifest.branch != branch || commit.is_some_and(|e| e != manifest.commit) {
            return Err(Error::PermissionDenied);
        }
        let snapshot = SnapshotView {
            branch,
            commit: manifest.commit,
            valid_at: Some(valid_at),
        };
        let auth = AuthContext {
            snapshot: snapshot.clone(),
            principal: caller.principal.clone(),
            namespace: caller.namespace.clone(),
            policy_tags: caller.policy_tags.clone(),
        };
        let ctx = cancel
            .read(
                self.host
                    .action_context(auth, caller.origin, GRAPH, Self::budget()),
            )
            .await?
            .into_owned();
        let mut registry = self.decisions.lock().await;
        let now = Instant::now();
        registry.active.retain(|_, e| e.expires > now);
        if let Some(event) = caller.event {
            if registry.admitted_events.contains(&event) {
                return registry
                    .active
                    .iter()
                    .find(|(_, e)| e.caller == *caller && e.snapshot == snapshot)
                    .map(|(id, _)| (id.clone(), false))
                    .ok_or(Error::PermissionDenied);
            }
            if registry.admitted_events.len() >= MAX_HOST_EVENTS {
                return Err(invalid(
                    "host event budget",
                    "trusted event capacity exceeded",
                ));
            }
        }
        if registry.active.len() >= MAX_CONTEXTS {
            return Err(invalid("decision budget", "too many live decisions"));
        }
        let mut nonce = [0; 32];
        getrandom::fill(&mut nonce).map_err(|_| invalid("context", "host entropy unavailable"))?;
        let id = URL_SAFE_NO_PAD.encode(nonce);
        if registry.active.contains_key(&id) {
            return Err(invalid("context", "failed to allocate unique handle"));
        }
        if let Some(event) = caller.event {
            registry.admitted_events.insert(event);
        }
        registry.active.insert(
            id.clone(),
            Arc::new(Entry {
                caller: caller.clone(),
                expires: now + self.ttl,
                snapshot,
                decision: Mutex::new(Decision {
                    ctx,
                    dispatch: None,
                }),
            }),
        );
        Ok((id, true))
    }
    pub async fn close(&self, caller: &Caller, context: &str) {
        let mut entries = self.decisions.lock().await;
        if entries
            .active
            .get(context)
            .is_some_and(|e| &e.caller == caller)
        {
            entries.active.remove(context);
        }
    }
    async fn entry(&self, caller: &Caller, id: &str) -> Result<Arc<Entry>> {
        self.decisions
            .lock()
            .await
            .active
            .get(id)
            .filter(|e| e.expires > Instant::now() && &e.caller == caller)
            .cloned()
            .ok_or(Error::PermissionDenied)
    }
    pub async fn call(
        &self,
        caller: &Caller,
        name: &str,
        arguments: Value,
        cancel: &CallCancel,
    ) -> Result<Value> {
        let tool = schema::tool(name)?;
        schema::check(&arguments, &tool["inputSchema"])?;
        if name == "onto_invoke_action" && arguments.get("artifact_handle").is_some() {
            let out = self
                .admin_actions
                .invoke(&self.host, caller, &arguments, cancel)
                .await?;
            schema::check(&out, &tool["outputSchema"])?;
            return Ok(out);
        }
        let (id, created) = if let Some(scope) = arguments.get("scope") {
            let commit = scope
                .get("commit")
                .map(|c| {
                    schema::string(&json!({"commit":c}), "commit").and_then(|s| {
                        s.parse()
                            .map(CommitEpoch)
                            .map_err(|_| invalid("commit", "expected u64"))
                    })
                })
                .transpose()?;
            self.open(
                caller,
                schema::string(scope, "branch")?,
                commit,
                schema::stamp(&scope["valid_at_ns"])?,
                cancel,
            )
            .await?
        } else {
            (schema::string(&arguments, "context_id")?.to_owned(), false)
        };
        let result = self
            .run(caller, name, &arguments, &id, cancel)
            .await
            .and_then(|out| {
                schema::check(&out, &tool["outputSchema"])?;
                Ok(out)
            });
        if created && result.is_err() {
            self.close(caller, &id).await;
        }
        result
    }
    async fn run(
        &self,
        caller: &Caller,
        name: &str,
        args: &Value,
        id: &str,
        cancel: &CallCancel,
    ) -> Result<Value> {
        let entry = self.entry(caller, id).await?;
        let mut state = cancel
            .read(async { Ok(entry.decision.lock().await) })
            .await?;
        if entry.expires <= Instant::now() {
            return Err(Error::PermissionDenied);
        }
        if name == "onto_invoke_action" {
            return tools::invoke(&self.host, &mut state, args, cancel).await;
        }
        if state.dispatch.is_some() {
            return Err(Error::PermissionDenied);
        }
        let task = async {
            match name {
                "onto_ground_entities" => tools::ground(&self.host, &mut state.ctx, id, args).await,
                "onto_expand_context" => tools::expand(&mut state.ctx, id, args).await,
                "onto_simulate_hypothesis" => {
                    sandbox::simulate(&self.host, &mut state.ctx, id, args, caller.origin).await
                }
                _ => Err(invalid("name", "unknown tool")),
            }
        };
        let result = cancel.read(task).await;
        if let Ok(value) = &result {
            let mut content = value.clone();
            if let Some(object) = content.as_object_mut() {
                object.remove("context_id");
            }
            let disclosure = serde_json::to_vec(&content)
                .map_err(|_| invalid("evidence", "invalid host result"))?;
            state.ctx.bind_evidence(&disclosure);
        }
        // Even an authorized rejection or truncated diagnostic may expose an
        // unenumerated dependency. Subsequent automatic dispatch fails closed.
        if result.is_err() {
            state.ctx.include_evidence(TrustTier::ExternalUntrusted);
        }
        result
    }
}
