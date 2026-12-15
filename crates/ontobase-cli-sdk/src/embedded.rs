use crate::{invalid, language, mcp::CallCancel};
use ontobase_kbox::{ActionDecision, KBox};
use ontobase_metamodel::{HierarchyBudget, OntologyDefinition};
use ontobase_query::{GovernanceView, QueryEngine, QuerySession};
use ontobase_reasoner::{ReasoningSession, program::Program};
use ontobase_runtime::{OntoBase, OntoBaseBuilder};
use ontobase_segment::graph::GraphBudget;
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::sync::Mutex;

const GRAPH: GraphBudget = GraphBudget {
    max_segments: 8,
    max_nodes: 100_000,
    max_edges: 500_000,
};
const MODULE_LIMIT: usize = 16 << 20;
#[derive(Debug, thiserror::Error)]
pub enum QueryFailure {
    #[error(transparent)]
    Engine(#[from] Error),
    #[error(transparent)]
    Language(#[from] language::LanguageError),
}
struct NamespacePolicy {
    storage: Arc<LocalStorage>,
    branch: BranchName,
}
impl NamespacePolicy {
    fn permitted(&self, ctx: &AuthContext, h: &FactHandle) -> bool {
        ctx.snapshot.branch == self.branch
            && h.tenant == self.branch.tenant
            && h.namespace == ctx.namespace
            && h.policy_tags.is_subset(&ctx.policy_tags)
    }
}
#[async_trait]
impl SecurityEvaluator for NamespacePolicy {
    async fn authorize_rdf_scope(&self, ctx: &AuthContext) -> Result<()> {
        if ctx.snapshot.branch == self.branch {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    async fn disclose_lake_core_schema(&self, ctx: &AuthContext) -> Result<bool> {
        Ok(ctx.snapshot.branch == self.branch
            && (ctx.principal.as_ref() == "operator" || ctx.policy_tags.contains("schema-reader")))
    }
    async fn authorize_bundle(&self, ctx: &AuthContext, _: BundlePermission) -> Result<()> {
        if ctx.snapshot.branch == self.branch && ctx.principal.as_ref() == "operator" {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    async fn memory_access_domain(&self, ctx: &AuthContext) -> Result<Option<Bytes>> {
        Ok((ctx.snapshot.branch == self.branch).then(|| Bytes::from_static(b"namespace-tags/v1")))
    }
    async fn authorize_memory_slot(&self, ctx: &AuthContext, _: MemorySlot) -> Result<()> {
        if ctx.snapshot.branch == self.branch
            && ctx.principal.as_ref() == "operator"
            && ctx.policy_tags.contains("memory-slot-authority")
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    async fn authorize_catalog(
        &self,
        ctx: &AuthContext,
        branch: &BranchName,
        permission: CatalogPermission,
    ) -> Result<()> {
        let operator = ctx.principal.as_ref() == "operator" && branch.tenant == self.branch.tenant;
        let scoped_archive = permission == CatalogPermission::PublishLake
            && branch == &self.branch
            && ctx.policy_tags.contains("lake-export");
        if ctx.snapshot.branch == self.branch && (operator || scoped_archive) {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    async fn authorize_grammar(&self, ctx: &AuthContext, _: ConceptId) -> Result<()> {
        if ctx.snapshot.branch == self.branch
            && (ctx.principal.as_ref() == "operator" || ctx.policy_tags.contains("schema-reader"))
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    async fn authorize_approval(
        &self,
        approver: &AuthContext,
        requester: &AuthContext,
        _: &ActionSpec,
    ) -> Result<()> {
        if approver.principal.as_ref() == "approval-officer"
            && approver.snapshot.branch == self.branch
            && requester.snapshot.branch == self.branch
            && approver.namespace == requester.namespace
            && requester.policy_tags.is_subset(&approver.policy_tags)
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    async fn authorize_receipt_read(
        &self,
        ctx: &AuthContext,
        key: &ActionReceiptKey,
    ) -> Result<()> {
        if ctx.snapshot.branch == self.branch
            && key.branch == self.branch
            && key.principal == ctx.principal
            && key.namespace == ctx.namespace
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    async fn filter_facts(&self, ctx: &AuthContext, facts: &[FactHandle]) -> Result<RoaringBitmap> {
        if facts.len() > u32::MAX as usize {
            return Err(invalid("facts", "candidate count exceeds u32"));
        }
        Ok(facts
            .iter()
            .enumerate()
            .filter(|(_, h)| self.permitted(ctx, h))
            .map(|(i, _)| i as u32)
            .collect())
    }
    async fn historical_grants(
        &self,
        ctx: &AuthContext,
        facts: &[FactHandle],
    ) -> Result<HistoryGrants> {
        HistoryGrants::time_invariant(&self.filter_facts(ctx, facts).await?, facts.len())
    }
    async fn allowed_ordinals(&self, ctx: &AuthContext, seg: SegmentId) -> Result<RoaringBitmap> {
        if ctx.snapshot.branch != self.branch {
            return Err(Error::PermissionDenied);
        }
        let manifest = self
            .storage
            .read_manifest(&self.branch, Some(ctx.snapshot.commit))
            .await?;
        if !manifest.segments.contains(&seg) {
            return Err(Error::PermissionDenied);
        }
        let mut mask = RoaringBitmap::new();
        mask.insert_range(0..self.storage.open_segment(seg).await?.node_count);
        Ok(mask)
    }
    async fn authorize_action_effects(
        &self,
        ctx: &AuthContext,
        _: &ActionSpec,
        prior: &[FactRecord],
        effects: &[FactChange],
    ) -> Result<()> {
        if ctx.snapshot.branch == self.branch
            && ctx.principal.as_ref() == "operator"
            && prior
                .iter()
                .chain(effects.iter().map(|c| &c.fact))
                .all(|f| self.permitted(ctx, &f.handle))
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
}
struct EmptyFederation;
#[async_trait]
impl FederationProvider for EmptyFederation {
    async fn resolve_table_provider(&self, _: &VirtualMappingId) -> Result<TableHandle> {
        Err(Error::NotFound {
            kind: "mapping",
            key: "no registered mapping".into(),
        })
    }
}

struct Sessions {
    host: Arc<OntoBase>,
    query: QueryEngine,
}
struct ReasonedActions {
    wasm: Arc<KBox>,
    scheduler: Arc<ReasoningSession>,
}
impl ReasonedActions {
    async fn execute(
        &self,
        req: ActionInvocation,
        ctx: &AuthContext,
        control: Option<ActionControl>,
    ) -> Result<ActionOutcome> {
        let result = self.wasm.invoke_receipted(req, ctx, control).await?;
        self.notify(ctx, result).await
    }
    async fn notify(&self, ctx: &AuthContext, result: ActionDecision) -> Result<ActionOutcome> {
        if let ActionDecision::Committed(receipt) = &result {
            self.scheduler
                .submit_committed(&ctx.snapshot.branch, receipt.commit)
                .await
                .map_err(|source| Error::SourceCommitted {
                    epoch: receipt.commit,
                    source: Box::new(source),
                })?;
        }
        Ok(result.into())
    }
}
#[async_trait]
impl ActionRuntime for ReasonedActions {
    async fn request_approval(
        &self,
        req: ActionInvocation,
        ctx: &AuthContext,
        control: ActionControl,
    ) -> Result<ActionOutcome> {
        self.wasm.request_approval(req, ctx, control).await
    }
    async fn resume_approved(
        &self,
        decision: &TrustedApproval,
        ctx: &AuthContext,
        control: ActionControl,
    ) -> Result<ActionOutcome> {
        let result = self.wasm.resume_receipted(decision, ctx, control).await?;
        self.notify(ctx, result).await
    }
    async fn invoke(&self, req: ActionInvocation, ctx: &AuthContext) -> Result<ActionOutcome> {
        self.execute(req, ctx, None).await
    }
    async fn invoke_controlled(
        &self,
        req: ActionInvocation,
        ctx: &AuthContext,
        control: ActionControl,
    ) -> Result<ActionOutcome> {
        self.execute(req, ctx, Some(control)).await
    }
}
async fn assemble(
    store: &Arc<LocalStorage>,
    branch: &BranchName,
    policy: &Arc<NamespacePolicy>,
    kbox: &Arc<KBox>,
) -> Result<Sessions> {
    let reasoner = Arc::new(
        ReasoningSession::open(
            store.clone(),
            store.clone(),
            branch.clone(),
            None,
            vec![],
            Default::default(),
            Default::default(),
        )
        .await?,
    );
    let actions = Arc::new(ReasonedActions {
        wasm: kbox.clone(),
        scheduler: reasoner.clone(),
    });
    let host = Arc::new(
        OntoBaseBuilder {
            storage: store.clone(),
            catalog: store.clone(),
            reasoner,
            security: policy.clone(),
            action_runtime: actions,
            federation: Arc::new(EmptyFederation),
        }
        .build(),
    );
    let query = host.query_engine(Default::default())?;
    Ok(Sessions { host, query })
}
fn io(e: std::io::Error) -> Error {
    Error::Backend {
        operation: "registered Wasm module",
        source: Box::new(e),
    }
}
fn module_path(dir: &Path, hash: [u8; 32]) -> PathBuf {
    dir.join(format!("{}.wasm", blake3::Hash::from_bytes(hash).to_hex()))
}

async fn restore_modules(dir: PathBuf, hashes: Vec<[u8; 32]>, kbox: Arc<KBox>) -> Result<()> {
    if hashes.is_empty() {
        return Ok(());
    }
    // Cranelift compilation is synchronous deployment work. Isolate it from
    // the caller's async polling stack, including embedders without Tokio.
    let load = move || {
        for hash in hashes {
            let mut bytes = Vec::new();
            match fs::File::open(module_path(&dir, hash)) {
                Ok(file) => file
                    .take(MODULE_LIMIT as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(io)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(io(e)),
            };
            if bytes.len() > MODULE_LIMIT || blake3::hash(&bytes).as_bytes() != &hash {
                return Err(invalid("module", "corrupt registered module"));
            }
            kbox.install_module(&bytes)?;
        }
        Ok(())
    };
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        return runtime
            .spawn_blocking(load)
            .await
            .map_err(|e| Error::Backend {
                operation: "restore registered Wasm modules",
                source: Box::new(e),
            })?;
    }
    let (send, receive) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("ontobase-module-loader".into())
        .spawn(move || {
            let _ = send.send(load());
        })
        .map_err(io)?;
    receive.await.map_err(|e| Error::Backend {
        operation: "restore registered Wasm modules",
        source: Box::new(e),
    })?
}

/// Trusted local composition root. Protocol handlers and language execution accept injected hosts.
pub struct Embedded {
    store: Arc<LocalStorage>,
    branch: BranchName,
    policy: Arc<NamespacePolicy>,
    kbox: Arc<KBox>,
    modules: PathBuf,
    sessions: RwLock<Arc<Sessions>>,
    writes: Mutex<()>,
}
impl Embedded {
    #[cfg(test)]
    pub(crate) fn action_counters(&self) -> (u64, u64) {
        (self.kbox.guest_calls(), self.kbox.commit_attempts())
    }
    /// Trusted embedding boundary; never exported as a CLI, MCP or Python RPC.
    pub fn approval_authority(&self) -> ApprovalAuthority {
        self.kbox.approval_authority()
    }
    pub async fn open(path: &Path, tenant: TenantId, branch: &str) -> Result<Self> {
        if branch.is_empty() || branch.len() > 255 {
            return Err(invalid("branch", "expected 1–255 bytes"));
        }
        let store = Arc::new(LocalStorage::open(path, [])?);
        let name = if branch == "main" {
            store.ensure_main(tenant)?
        } else {
            BranchName {
                tenant,
                name: branch.into(),
            }
        };
        let snap = store.read_manifest(&name, None).await?;
        let policy = Arc::new(NamespacePolicy {
            storage: store.clone(),
            branch: name.clone(),
        });
        let kbox = Arc::new(KBox::new(
            store.clone(),
            store.clone(),
            ontobase_runtime::extraction::source_security(
                store.clone(),
                store.clone(),
                policy.clone(),
            ),
            Default::default(),
        )?);
        let modules = path.join("wasm");
        if let Some(model) = store.read_ontology(tenant, snap.schema).await? {
            let model = OntologyDefinition::from_bytes(&model)
                .map_err(|e| invalid("ontology", e.to_string()))?;
            let hashes = model
                .actions
                .iter()
                .filter_map(|a| a.module_digest)
                .collect();
            restore_modules(modules.clone(), hashes, kbox.clone()).await?;
        }
        let sessions = assemble(&store, &name, &policy, &kbox).await?;
        if snap.schema.0 != 0 {
            sessions
                .host
                .reasoner()
                .submit_committed(&name, snap.commit)
                .await?
        }
        Ok(Self {
            store,
            branch: name,
            policy,
            kbox,
            modules,
            sessions: RwLock::new(Arc::new(sessions)),
            writes: Mutex::new(()),
        })
    }
    fn sessions(&self) -> Arc<Sessions> {
        self.sessions
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    /// The built-in policy has no external grants. Schema replacement and
    /// restoration construct fresh sessions, and therefore a new cache.
    pub fn enable_view_cache(
        &self,
        slot: usize,
        ctx: &AuthContext,
        mode: ontobase_query::CacheMode,
    ) -> Result<()> {
        self.host().enable_view_cache(
            slot,
            ctx,
            mode,
            Arc::new(std::sync::atomic::AtomicU64::new(1)),
        )
    }
    pub(crate) async fn sparql_ticket(
        &self,
        ctx: &AuthContext,
        view: GovernanceView,
        limit: ReasoningBudget,
    ) -> Result<Option<ontobase_query::CacheTicket>> {
        let ticket = self
            .sessions()
            .query
            .cache_ticket(ctx, view, limit, [3, 0, 0, 0, 0, 0])
            .await?;
        if ticket.is_some() && view == GovernanceView::Global {
            let model = self.model_at(Some(ctx.snapshot.commit)).await?;
            if !model.rbox.functional.is_empty() || !model.tbox.disjoint_classes.is_empty() {
                return Ok(None);
            }
        }
        Ok(ticket)
    }
    pub fn host(&self) -> Arc<OntoBase> {
        self.sessions().host.clone()
    }
    pub(crate) async fn reload_after_restore(&self, epoch: CommitEpoch) -> Result<()> {
        let sessions = assemble(&self.store, &self.branch, &self.policy, &self.kbox)
            .await
            .map_err(|source| Error::SourceCommitted {
                epoch,
                source: Box::new(source),
            })?;
        *self.sessions.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(sessions);
        Ok(())
    }
    pub fn branch(&self) -> &BranchName {
        &self.branch
    }
    pub fn install_module(&self, bytes: &[u8]) -> Result<[u8; 32]> {
        if bytes.len() > MODULE_LIMIT {
            return Err(invalid("module", "module exceeds 16 MiB"));
        }
        let hash = self.kbox.install_module(bytes)?;
        fs::create_dir_all(&self.modules).map_err(io)?;
        let path = module_path(&self.modules, hash);
        // Publish only complete bytes under the content-derived name. Distinct installers
        // can race; a previously published file must contain this exact module.
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|_| invalid("module", "OS random unavailable"))?;
        let temp = self
            .modules
            .join(format!(".{:032x}.tmp", u128::from_ne_bytes(random)));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(io)?;
        let result = (|| {
            file.write_all(bytes).map_err(io)?;
            file.sync_all().map_err(io)?;
            drop(file);
            if path.try_exists().map_err(io)? {
                let mut existing = Vec::new();
                fs::File::open(&path)
                    .map_err(io)?
                    .take(MODULE_LIMIT as u64 + 1)
                    .read_to_end(&mut existing)
                    .map_err(io)?;
                if existing != bytes {
                    return Err(invalid("module", "content address mismatch"));
                }
            } else {
                fs::rename(&temp, &path).map_err(io)?;
            }
            #[cfg(unix)]
            fs::File::open(&self.modules)
                .and_then(|f| f.sync_all())
                .map_err(io)?;
            Ok(hash)
        })();
        let cleanup = match fs::remove_file(&temp) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        };
        result.and_then(|v| cleanup.map(|_| v).map_err(io))
    }
    pub async fn context(
        &self,
        principal: &str,
        namespace: &str,
        commit: Option<CommitEpoch>,
        valid_at: Option<TimestampNs>,
    ) -> Result<AuthContext> {
        if principal.is_empty() || namespace.is_empty() {
            return Err(invalid("identity", "empty identity or namespace"));
        }
        let snap = self.store.read_manifest(&self.branch, commit).await?;
        if commit.is_some_and(|e| e != snap.commit) {
            return Err(invalid("commit", "not a source commit of this branch"));
        }
        Ok(AuthContext {
            principal: principal.into(),
            namespace: namespace.into(),
            policy_tags: Default::default(),
            snapshot: SnapshotView {
                branch: self.branch.clone(),
                commit: snap.commit,
                valid_at,
            },
        })
    }
    pub async fn define_schema(
        &self,
        model: &OntologyDefinition,
        expected_schema: SchemaEpoch,
    ) -> Result<CommitEpoch> {
        self.define_schema_controlled(model, expected_schema, &CallCancel::default())
            .await
    }
    pub(crate) async fn admit_write(
        &self,
        cancel: &CallCancel,
    ) -> Result<tokio::sync::MutexGuard<'_, ()>> {
        let guard = cancel.read(async { Ok(self.writes.lock().await) }).await?;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled {
                operation: "write admission",
            });
        }
        Ok(guard)
    }
    pub(crate) async fn define_schema_controlled(
        &self,
        model: &OntologyDefinition,
        expected_schema: SchemaEpoch,
        cancel: &CallCancel,
    ) -> Result<CommitEpoch> {
        let _guard = self.admit_write(cancel).await?;
        let catalog = self.host();
        let expected = catalog.catalog().branch_version(&self.branch).await?;
        if expected.schema != expected_schema {
            return Err(invalid("expected_schema", "schema changed"));
        }
        let compiled = model
            .compile(HierarchyBudget::default())
            .map_err(|e| invalid("schema", e.to_string()))?;
        Program::compile(&compiled, vec![], Default::default())
            .map_err(|e| invalid("rules", e.to_string()))?;
        let bytes = model
            .to_bytes()
            .map_err(|e| invalid("ontology", e.to_string()))?;
        cancel.read(async { Ok(()) }).await?;
        let published = catalog
            .catalog()
            .publish_schema(&expected, Bytes::from(bytes))
            .await?;
        if published.commit == expected.head {
            return Ok(published.commit);
        }
        let sessions = assemble(&self.store, &self.branch, &self.policy, &self.kbox)
            .await
            .map_err(|source| Error::SourceCommitted {
                epoch: published.commit,
                source: Box::new(source),
            })?;
        let host = sessions.host.clone();
        *self.sessions.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(sessions);
        host.reasoner()
            .submit_committed(&self.branch, published.commit)
            .await
            .map_err(|source| Error::SourceCommitted {
                epoch: published.commit,
                source: Box::new(source),
            })?;
        Ok(published.commit)
    }
    pub async fn write(
        &self,
        writes: WriteBatch,
        media: MediaBatch,
        expected_head: Option<CommitEpoch>,
    ) -> Result<CommitEpoch> {
        let _guard = self.writes.lock().await;
        self.write_admitted(writes, media, expected_head).await
    }
    pub(crate) async fn write_admitted(
        &self,
        writes: WriteBatch,
        media: MediaBatch,
        expected_head: Option<CommitEpoch>,
    ) -> Result<CommitEpoch> {
        let epoch = self
            .store
            .apply_multimodal(
                writes,
                media,
                WriteOptions {
                    branch: self.branch.clone(),
                    expected_head,
                },
            )
            .await?;
        self.host()
            .reasoner()
            .submit_committed(&self.branch, epoch)
            .await
            .map_err(|source| Error::SourceCommitted {
                epoch,
                source: Box::new(source),
            })?;
        Ok(epoch)
    }
    pub async fn wait(&self, epoch: CommitEpoch, timeout: Duration) -> Result<CommitEpoch> {
        self.host().reasoner().wait_entailed(epoch, timeout).await
    }
    pub async fn session(&self, ctx: AuthContext) -> Result<QuerySession> {
        self.session_with_view(ctx, GovernanceView::Global).await
    }
    pub async fn session_with_view(
        &self,
        ctx: AuthContext,
        view: GovernanceView,
    ) -> Result<QuerySession> {
        self.sessions()
            .query
            .open_with_view(
                ctx,
                EntailmentRead::ReadMyWrites,
                GRAPH,
                Default::default(),
                view,
            )
            .await
    }
    pub(crate) async fn rdf_session(
        &self,
        ctx: AuthContext,
        budget: ReasoningBudget,
    ) -> Result<ontobase_query::RdfQuerySession> {
        self.rdf_session_with_view(ctx, budget, GovernanceView::Global)
            .await
    }
    pub(crate) async fn rdf_session_with_view(
        &self,
        ctx: AuthContext,
        budget: ReasoningBudget,
        view: GovernanceView,
    ) -> Result<ontobase_query::RdfQuerySession> {
        self.sessions()
            .query
            .open_rdf_with_view(ctx, budget, view)
            .await
    }
    pub async fn query(
        &self,
        ctx: AuthContext,
        dialect: language::Dialect,
        text: &str,
        params: &BTreeMap<String, Value>,
    ) -> std::result::Result<language::QueryResult, QueryFailure> {
        self.query_with_view(ctx, dialect, text, params, GovernanceView::Global)
            .await
    }
    pub async fn query_with_view(
        &self,
        ctx: AuthContext,
        dialect: language::Dialect,
        text: &str,
        params: &BTreeMap<String, Value>,
        view: GovernanceView,
    ) -> std::result::Result<language::QueryResult, QueryFailure> {
        let query = language::parse(dialect, text)?;
        let sessions = self.sessions();
        let session = sessions
            .query
            .open_with_view(
                ctx,
                EntailmentRead::ReadMyWrites,
                GRAPH,
                Default::default(),
                view,
            )
            .await?;
        Ok(
            language::execute_parsed(&sessions.host, &session, query, params, Default::default())
                .await?,
        )
    }
    pub async fn model_at(&self, commit: Option<CommitEpoch>) -> Result<OntologyDefinition> {
        let snap = self.store.read_manifest(&self.branch, commit).await?;
        let bytes = self
            .store
            .read_ontology(self.branch.tenant, snap.schema)
            .await?
            .ok_or_else(|| invalid("schema", "define an ontology before writing facts"))?;
        OntologyDefinition::from_bytes(&bytes).map_err(|e| invalid("schema", e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reloading_registered_wasm_preserves_digest_checks_with_and_without_tokio() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let db = rt
            .block_on(Embedded::open(dir.path(), TenantId(7), "main"))
            .unwrap();
        let module = include_bytes!("../tests/fixtures/receipt.wasm");
        let digest = *blake3::hash(module).as_bytes();
        let file = module_path(dir.path(), digest);
        let load = || restore_modules(dir.path().to_path_buf(), vec![digest], db.kbox.clone());
        rt.block_on(load()).unwrap();
        fs::write(&file, b"bad-digest").unwrap();
        for err in [rt.block_on(load()), futures_executor::block_on(load())] {
            assert!(matches!(
                err,
                Err(Error::InvalidInput {
                    field: "module",
                    ..
                })
            ));
        }
        fs::write(&file, module).unwrap();
        rt.block_on(load()).unwrap();
        futures_executor::block_on(load()).unwrap();
        assert_eq!(db.kbox.guest_calls(), 0);
    }

    #[test]
    fn cancelled_schema_waiter_leaves_catalog_and_manifest_unchanged() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let root = tempfile::tempdir().unwrap();
            let db = Embedded::open(root.path(), TenantId(9), "main")
                .await
                .unwrap();
            let before = db.store.read_manifest(db.branch(), None).await.unwrap();
            let guard = db.writes.lock().await;
            let token = CallCancel::default();
            let model = OntologyDefinition::new(1, 1);
            let mut queued = Box::pin(db.define_schema_controlled(&model, before.schema, &token));
            assert!(
                tokio::time::timeout(Duration::from_millis(5), &mut queued)
                    .await
                    .is_err()
            );
            token.cancel();
            assert!(matches!(queued.await, Err(Error::Cancelled { .. })));
            drop(guard);
            let after = db.store.read_manifest(db.branch(), None).await.unwrap();
            assert_eq!((before.commit, before.schema), (after.commit, after.schema));
            assert!(
                db.store
                    .read_ontology(db.branch().tenant, SchemaEpoch(1))
                    .await
                    .unwrap()
                    .is_none()
            );
        });
    }
}
