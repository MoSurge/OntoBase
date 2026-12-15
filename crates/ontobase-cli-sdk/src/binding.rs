//! Operations exposed by the trusted embedded-language binding. Tool calls use the MCP service.
use crate::{
    Embedded, InputChange, QueryFailure, invalid,
    language::Dialect,
    mcp::{CallCancel, Caller, DecisionService},
    wire,
};
use ontobase_metamodel::Datatype;
use ontobase_query::GovernanceView;
use ontobase_traits::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    future::Future,
    path::Path,
    sync::{Arc, RwLock},
    time::Duration,
};

pub struct Binding {
    db: Embedded,
    archives: crate::archive::Archives,
    memory: crate::memory_api::MemoryOperations,
    tools: RwLock<Arc<DecisionService>>,
    principal: String,
    namespace: String,
}

/// The W3C interface has its own request type; older embedded clients retain
/// their exhaustively matched request enum and wire contract.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum W3cRequest {
    ImportRdf {
        format: String,
        base: Option<String>,
        key: String,
    },
    ExportRdf {
        format: String,
        #[serde(default)]
        inferred: bool,
        #[serde(default = "global", deserialize_with = "decode_view")]
        consistency_view: GovernanceView,
    },
    Sparql {
        source: String,
        #[serde(default = "global", deserialize_with = "decode_view")]
        consistency_view: GovernanceView,
    },
    QueryView {
        dialect: String,
        text: String,
        params: BTreeMap<String, Value>,
        #[serde(default = "global", deserialize_with = "decode_view")]
        consistency_view: GovernanceView,
    },
}

pub fn consistency_view(s: &str) -> std::result::Result<GovernanceView, &'static str> {
    match s {
        "global" => Ok(GovernanceView::Global),
        "authorized_domain" => Ok(GovernanceView::AuthorizedDomain),
        _ => Err("expected global or authorized_domain"),
    }
}
pub(crate) fn global() -> GovernanceView {
    GovernanceView::Global
}
pub(crate) fn decode_view<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<GovernanceView, D::Error> {
    consistency_view(&String::deserialize(d)?).map_err(serde::de::Error::custom)
}

pub fn w3c_error(err: crate::interop::InteropError) -> Value {
    match err {
        crate::interop::InteropError::Engine(e) => diagnostic(&e),
        crate::interop::InteropError::Rdf(e) => json!(e),
        crate::interop::InteropError::Sparql(e) => json!(e),
    }
}

pub fn rdf_receipt(receipt: ActionReceipt) -> Value {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    json!({"commit": receipt.commit.0.to_string(), "output": URL_SAFE_NO_PAD.encode(receipt.output)})
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Memory {
        commit: u64,
        valid_at: i64,
        operation: crate::memory_api::MemoryRequest,
    },
    BindStream {
        commit: u64,
        valid_at: i64,
        directory: std::path::PathBuf,
        config: crate::memory_api::LocalStreamConfig,
    },
    Archive {
        commit: u64,
        operation: crate::archive::Operation,
    },
    ExportBundle {
        commit: u64,
        directory: std::path::PathBuf,
    },
    LakeFiles {
        commit: u64,
        directory: std::path::PathBuf,
    },
    ImportBundle {
        commit: u64,
        directory: std::path::PathBuf,
        key: String,
    },
    Extract {
        commit: u64,
        valid_at: i64,
        input: crate::extraction::Input,
    },
    Grammar {
        commit: u64,
        valid_at: Option<i64>,
        class: String,
        dialect: String,
    },
    DefineSchema {
        model: Value,
        expected_schema: u64,
    },
    Write {
        changes: Vec<InputChange>,
        expected_head: Option<u64>,
    },
    Wait {
        commit: u64,
        timeout_ms: u64,
    },
    Snapshot {
        commit: Option<u64>,
        valid_at: Option<i64>,
    },
    Query {
        commit: u64,
        valid_at: Option<i64>,
        dialect: String,
        text: String,
        params: BTreeMap<String, Value>,
    },
    Explain {
        commit: u64,
        valid_at: i64,
        subject: String,
        predicate: String,
        object: Value,
        top_k: usize,
    },
    Decision {
        commit: u64,
        valid_at: i64,
    },
    Tool {
        name: String,
        arguments: Value,
    },
    CloseDecision {
        context_id: String,
    },
}
impl Request {
    pub fn may_commit(&self) -> bool {
        matches!(
            self,
            Self::DefineSchema { .. } | Self::Write { .. } | Self::Extract { .. }
        ) || matches!(
            self,
            Self::ExportBundle { .. }
                | Self::LakeFiles { .. }
                | Self::ImportBundle { .. }
                | Self::Memory { .. }
                | Self::BindStream { .. }
        ) || matches!(self, Self::Archive{operation,..} if operation.may_commit())
            || matches!(self,Self::Tool{name,..} if name=="onto_invoke_action")
    }
}
pub fn diagnostic(error: &Error) -> Value {
    let code = match error {
        Error::ConstraintViolations { violations } => {
            return json!({"code":"SHACLViolation","message":"write violates shapes","violations":violations.iter().map(|v|json!({"focus_node":wire::node_hex(v.focus_node),"shape_id":v.shape_id,"constraint":v.constraint,"path":v.path,"message":v.message})).collect::<Vec<_>>()});
        }
        Error::Conflict { expected, actual } => {
            return json!({"code":"Conflict","message":"source commit changed","expected":expected.0.to_string(),"actual":actual.0.to_string()});
        }
        Error::SourceCommitted { epoch, source } => {
            return json!({"code":"SourceCommitted","message":"source committed; entailment pending","commit":epoch.0.to_string(),"cause":diagnostic(source)});
        }
        Error::ReasoningBudget {
            resource,
            used,
            limit,
            ..
        } => {
            return json!({"code":"BudgetExceeded","message":"reasoning budget exhausted","resource":resource,"used":used,"limit":limit});
        }
        Error::PermissionDenied => "PermissionDenied",
        Error::Fenced => "Fenced",
        Error::LeaseExpired => "LeaseExpired",
        Error::IdempotencyConflict => "IdempotencyConflict",
        Error::Timeout { .. } => "Timeout",
        Error::Cancelled { .. } => "Cancelled",
        Error::InvalidInput { .. } => "InvalidInput",
        Error::Unsupported { .. } => "Unsupported",
        Error::NotEntailed { .. } => "NotEntailed",
        Error::NotFound { .. } => "NotFound",
        _ => "BackendError",
    };
    json!({"code":code,"message":error.to_string()})
}
pub fn failure(e: QueryFailure) -> Value {
    match e {
        QueryFailure::Engine(e) => diagnostic(&e),
        QueryFailure::Language(e) => json!(e),
    }
}
fn scores(s: &ExactScores) -> Value {
    let exact = |n: &ExactDyadic| json!({"numerator_le":n.numerator_le.iter().map(ToString::to_string).collect::<Vec<_>>(),"fractional_bits":n.fractional_bits});
    json!({"viterbi":exact(&s.viterbi),"godel":exact(&s.godel),"tropical":exact(&s.tropical)})
}
fn proof_tree(p: &ProofNode) -> Value {
    let children=p.premises.iter().map(|child|match child{
        Evidence::Inferred(node)=>proof_tree(node),
        Evidence::Stated(f)=>json!({"fact_id":wire::node_hex(NodeId::Fact(f.handle.id)),"kind":"Stated","trust":format!("{:?}",f.handle.trust)}),
    }).collect::<Vec<_>>();
    json!({"rule":p.rule,"subject":wire::node_hex(p.conclusion.subject),"predicate":format!("{:08x}",p.conclusion.predicate.get()),
        "valid_start_ns":p.valid.start().0.to_string(),"valid_end_ns":p.valid.end().map(|t|t.0.to_string()),"premises":children})
}
impl Binding {
    /// Explicit process-local opt-in for this fixed embedded identity.
    /// The transport request enums intentionally expose no cache administration.
    pub async fn enable_view_cache(&self) -> ontobase_traits::Result<()> {
        let ctx = self
            .db
            .context(&self.principal, &self.namespace, None, None)
            .await?;
        self.db
            .enable_view_cache(0, &ctx, ontobase_query::CacheMode::Projection)
    }

    pub async fn execute_w3c(
        &self,
        commit: u64,
        valid_at: Option<i64>,
        request: W3cRequest,
        input: &[u8],
        cancel: &CallCancel,
    ) -> std::result::Result<Value, Value> {
        let ctx = self
            .ctx(Some(commit), valid_at)
            .await
            .map_err(|e| diagnostic(&e))?;
        let format = |name: &str| {
            name.parse()
                .map_err(|e: &'static str| diagnostic(&invalid("format", e)))
        };
        if let W3cRequest::ImportRdf {
            format: name,
            base,
            key,
        } = request
        {
            return crate::interop::import_rdf(
                &self.db,
                &ctx,
                format(&name)?,
                input,
                base.as_deref(),
                &key,
                cancel,
            )
            .await
            .map(rdf_receipt)
            .map_err(w3c_error);
        }
        if !input.is_empty() {
            return Err(diagnostic(&invalid("document", "unexpected query input")));
        }
        cancel_read(
            async {
                match request {
                    W3cRequest::ExportRdf {
                        format: name,
                        inferred,
                        consistency_view,
                    } => {
                        let bytes = crate::interop::export_rdf_with_view(
                            &self.db,
                            ctx,
                            format(&name)?,
                            inferred,
                            consistency_view,
                        )
                        .await
                        .map_err(w3c_error)?;
                        let text = String::from_utf8(bytes)
                            .map_err(|_| diagnostic(&invalid("RDF output", "invalid UTF-8")))?;
                        Ok(json!({"format":name,"document":text}))
                    }
                    W3cRequest::Sparql {
                        source,
                        consistency_view,
                    } => crate::interop::sparql_with_view(&self.db, ctx, &source, consistency_view)
                        .await
                        .map_err(w3c_error),
                    W3cRequest::QueryView {
                        dialect,
                        text,
                        params,
                        consistency_view,
                    } => {
                        let dialect = Dialect::parse(&dialect).map_err(|e| json!(e))?;
                        let rows = self
                            .db
                            .query_with_view(ctx, dialect, &text, &params, consistency_view)
                            .await
                            .map_err(failure)?;
                        Ok(json!(rows))
                    }
                    W3cRequest::ImportRdf { .. } => {
                        Err(diagnostic(&invalid("RDF", "unexpected write operation")))
                    }
                }
            },
            cancel,
        )
        .await
    }
    pub async fn open(
        path: &Path,
        tenant: u16,
        branch: &str,
        principal: String,
        namespace: String,
    ) -> Result<Self> {
        let db = Embedded::open(path, TenantId(tenant), branch).await?;
        let tools = RwLock::new(Arc::new(DecisionService::new(db.host())));
        Ok(Self {
            db,
            archives: Default::default(),
            memory: Default::default(),
            tools,
            principal,
            namespace,
        })
    }
    pub fn caller(&self, trusted: bool) -> Result<Caller> {
        let tenant = self.db.branch().tenant;
        Ok(if trusted {
            self.require_operator()?;
            // This entry point is restricted to trusted in-process applications; the
            // network transport never lets a model attest its own provenance.
            let mut event = [0; 32];
            getrandom::fill(&mut event).map_err(|_| invalid("event", "OS random unavailable"))?;
            Caller::from_host_event(
                tenant,
                self.principal.as_str(),
                self.namespace.as_str(),
                Default::default(),
                event,
                TrustTier::UserDirect,
            )
        } else {
            Caller::external(
                tenant,
                self.principal.as_str(),
                self.namespace.as_str(),
                Default::default(),
            )
        })
    }
    fn require_operator(&self) -> Result<()> {
        if self.principal == "operator" {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    pub fn install(&self, bytes: &[u8]) -> Result<String> {
        self.require_operator()?;
        Ok(blake3::Hash::from_bytes(self.db.install_module(bytes)?)
            .to_hex()
            .to_string())
    }
    fn service(&self) -> Arc<DecisionService> {
        self.tools.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
    async fn ctx(&self, c: Option<u64>, t: Option<i64>) -> Result<AuthContext> {
        self.db
            .context(
                &self.principal,
                &self.namespace,
                c.map(CommitEpoch),
                t.map(TimestampNs),
            )
            .await
    }
    pub async fn execute(
        &self,
        caller: &Caller,
        request: Request,
        cancel: &CallCancel,
    ) -> std::result::Result<Value, Value> {
        if cancel.is_cancelled() {
            return Err(diagnostic(&Error::Cancelled {
                operation: "embedded request",
            }));
        }
        if matches!(
            &request,
            Request::DefineSchema { .. } | Request::Write { .. }
        ) {
            self.require_operator().map_err(|e| diagnostic(&e))?;
        }
        let writes = request.may_commit();
        let execute = async {
            let restores = matches!(
                &request,
                Request::ImportBundle { .. }
                    | Request::Archive {
                        operation: crate::archive::Operation::ImportBundle { .. },
                        ..
                    }
            );
            let _writer = if restores {
                Some(
                    self.db
                        .admit_write(cancel)
                        .await
                        .map_err(|e| diagnostic(&e))?,
                )
            } else {
                None
            };
            let result = self
                .dispatch(caller, request, cancel)
                .await
                .map_err(failure)?;
            if restores {
                let epoch = result["commit"]
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| diagnostic(&invalid("commit", "invalid import receipt")))?;
                self.db
                    .reload_after_restore(CommitEpoch(epoch))
                    .await
                    .map_err(|e| diagnostic(&e))?;
                *self.tools.write().unwrap_or_else(|e| e.into_inner()) =
                    Arc::new(DecisionService::new(self.db.host()));
            }
            Ok(result)
        };
        if writes {
            execute.await
        } else {
            cancel_read(execute, cancel).await
        }
    }
    async fn dispatch(
        &self,
        caller: &Caller,
        request: Request,
        cancel: &CallCancel,
    ) -> std::result::Result<Value, QueryFailure> {
        let output = match request {
            Request::Memory {
                commit,
                valid_at,
                operation,
            } => {
                let mut ctx = self.ctx(Some(commit), Some(valid_at)).await?;
                if self.principal == "operator" {
                    ctx.policy_tags.insert("memory-slot-authority".into());
                }
                self.memory
                    .run(&self.db.host(), &ctx, operation, &cancel.write_control())
                    .await?
            }
            Request::BindStream {
                commit,
                valid_at,
                directory,
                config,
            } => {
                self.require_operator()?;
                let mut ctx = self.ctx(Some(commit), Some(valid_at)).await?;
                ctx.policy_tags.insert("memory-slot-authority".into());
                self.memory
                    .bind_local(
                        &self.db.host(),
                        &ctx,
                        &directory,
                        config,
                        &cancel.write_control(),
                    )
                    .await?;
                json!({})
            }
            Request::Archive { commit, operation } => {
                self.archives
                    .run(
                        &self.db.host(),
                        &self.ctx(Some(commit), None).await?,
                        operation,
                        &cancel.write_control(),
                    )
                    .await?
            }
            Request::LakeFiles { commit, directory } => {
                crate::archive::lake_files::export(
                    &self.db.host(),
                    &self.ctx(Some(commit), None).await?,
                    &directory,
                    &cancel.write_control(),
                )
                .await?
            }
            Request::ExportBundle { commit, directory } => {
                crate::archive::directory::export(
                    &self.db.host(),
                    &self.ctx(Some(commit), None).await?,
                    &directory,
                    &cancel.write_control(),
                )
                .await?
            }
            Request::ImportBundle {
                commit,
                directory,
                key,
            } => {
                crate::archive::directory::restore(
                    &self.db.host(),
                    &self.ctx(Some(commit), None).await?,
                    &directory,
                    &key,
                    &cancel.write_control(),
                )
                .await?
            }
            Request::Extract {
                commit,
                valid_at,
                input,
            } => {
                crate::extraction::submit(
                    &self.db.host(),
                    &self.ctx(Some(commit), Some(valid_at)).await?,
                    input,
                    cancel.write_control(),
                )
                .await?
            }
            Request::Grammar {
                commit,
                valid_at,
                class,
                dialect,
            } => {
                crate::extraction::grammar(
                    &self.db.host(),
                    &self.ctx(Some(commit), valid_at).await?,
                    &class,
                    &dialect,
                )
                .await?
            }
            Request::DefineSchema {
                model,
                expected_schema,
            } => {
                let host = self.db.host();
                // Parse the catalog with serde_json's object-key deserializer.
                // Serde's internally tagged enum buffer loses integer map keys.
                let model =
                    serde_json::from_value(model).map_err(|e| invalid("schema", e.to_string()))?;
                let e = self
                    .db
                    .define_schema_controlled(&model, SchemaEpoch(expected_schema), cancel)
                    .await?;
                let new = self.db.host();
                if !Arc::ptr_eq(&host, &new) {
                    *self.tools.write().unwrap_or_else(|e| e.into_inner()) =
                        Arc::new(DecisionService::new(new));
                }
                json!(e.0)
            }
            Request::Write {
                changes,
                expected_head,
            } => json!(
                self.db
                    .write_inputs(
                        changes,
                        &self.namespace,
                        expected_head.map(CommitEpoch),
                        cancel
                    )
                    .await?
                    .0
            ),
            Request::Wait { commit, timeout_ms } => json!(
                self.db
                    .wait(
                        CommitEpoch(commit),
                        Duration::from_millis(timeout_ms.min(300_000))
                    )
                    .await?
                    .0
            ),
            Request::Snapshot { commit, valid_at } => {
                json!(self.ctx(commit, valid_at).await?.snapshot.commit.0)
            }
            Request::Query {
                commit,
                valid_at,
                dialect,
                text,
                params,
            } => {
                let rows = self
                    .db
                    .query(
                        self.ctx(Some(commit), valid_at).await?,
                        Dialect::parse(&dialect)?,
                        &text,
                        &params,
                    )
                    .await?;
                json!(rows)
            }
            Request::Explain {
                commit,
                valid_at,
                subject,
                predicate,
                object,
                top_k,
            } => {
                if !(1..=128).contains(&top_k) {
                    return Err(invalid("top_k", "expected 1..128").into());
                }
                let model = self.db.model_at(Some(CommitEpoch(commit))).await?;
                let p = wire::pred(&predicate)?;
                let datatype = model
                    .tbox
                    .predicates
                    .get(&p.get())
                    .map(|p| p.datatype)
                    .or_else(|| (p.get() == model.abox.type_predicate).then_some(Datatype::Node))
                    .ok_or_else(|| invalid("predicate", "unknown"))?;
                let host = self.db.host();
                let subject = wire::node(&subject)?;
                let sess = self
                    .db
                    .session(self.ctx(Some(commit), Some(valid_at)).await?)
                    .await?;
                let Some(object) =
                    wire::lookup_value(&object, &datatype, host.storage(), self.db.branch())
                        .await?
                else {
                    return Ok(Value::Null);
                };
                let triple = ReasoningTriple {
                    subject,
                    predicate: p,
                    object,
                };
                match sess
                    .explain(
                        triple,
                        ExplainOptions {
                            top_k,
                            ..Default::default()
                        },
                    )
                    .await?
                {
                    None => Value::Null,
                    Some(ex) => {
                        json!({"commit":ex.snapshot.commit.0,"complete":ex.result.complete,"scores":scores(&ex.result.scores),
                                "proofs":ex.result.proofs.iter().map(|p|json!({"tree":proof_tree(&p.tree),"scores":scores(&p.scores),"trust":format!("{:?}",p.trust)})).collect::<Vec<_>>()})
                    }
                }
            }
            Request::Decision { commit, valid_at } => json!(
                self.service()
                    .start(
                        caller,
                        &self.db.branch().name,
                        Some(CommitEpoch(commit)),
                        TimestampNs(valid_at),
                        cancel
                    )
                    .await?
            ),
            Request::Tool { name, arguments } => {
                self.service()
                    .call(caller, &name, arguments, cancel)
                    .await?
            }
            Request::CloseDecision { context_id } => {
                self.service().close(caller, &context_id).await;
                Value::Null
            }
        };
        Ok(output)
    }
}
async fn cancel_read<F: Future<Output = std::result::Result<Value, Value>>>(
    f: F,
    cancel: &CallCancel,
) -> std::result::Result<Value, Value> {
    let mut f = std::pin::pin!(f);
    loop {
        if cancel.is_cancelled() {
            return Err(diagnostic(&Error::Cancelled {
                operation: "embedded read",
            }));
        }
        if let Ok(r) = tokio::time::timeout(Duration::from_millis(10), &mut f).await {
            return r;
        }
    }
}
