//! Read capabilities bind immutable query descriptors to one authorization scope.
//! Each chunk re-executes authorization at that snapshot and verifies the digest.
#[cfg(test)]
mod tests;
use super::{Caller, TTL};
use crate::binding::{decode_view, global};
use crate::{
    Embedded,
    interop::InteropError,
    invalid,
    rdf::{Format, MAX_DOCUMENT},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ontobase_query::GovernanceView;
use ontobase_traits::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Instant,
};

/// A trusted host constructs these inputs. There is no wire deserializer.
#[derive(Clone, PartialEq, Eq)]
pub struct RdfImport {
    pub format: Format,
    pub bytes: Bytes,
    pub base: Option<String>,
    pub key: String,
}
impl RdfImport {
    pub(super) fn validate(&self) -> Result<()> {
        crate::rdf::check_input_size(&self.bytes)
            .map_err(|e| domain_error(InteropError::Rdf(e)))?;
        if self.key.is_empty() || self.key.len() > 256 {
            return Err(invalid("RDF input", "key outside bounds"));
        }
        if let Some(base) = &self.base {
            crate::rdf::resolve_iri(base, None).map_err(|e| invalid("base", e))?;
        }
        Ok(())
    }
}
pub(super) fn domain_error(err: InteropError) -> Error {
    match err {
        InteropError::Engine(e) => e,
        other => invalid("W3C", crate::binding::w3c_error(other).to_string()),
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Params {
    pub(super) context_id: Option<String>,
    commit: String,
    valid_at: Option<String>,
    operation: Operation,
    #[serde(rename = "_meta")]
    _meta: Value,
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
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
    ReadChunk {
        handle: String,
        offset: usize,
        length: usize,
    },
}
#[derive(Clone)]
enum Projection {
    Export(Format, bool, GovernanceView),
    Query(String, GovernanceView),
}
impl Projection {
    fn trust(&self, bytes: &[u8], point: bool) -> Result<TrustTier> {
        // Whole graph exports, omissions, and empty/negative/ordered results
        // carry control dependencies beyond the returned positive witnesses.
        let Self::Query(source, _) = self else {
            return Ok(TrustTier::ExternalUntrusted);
        };
        if !point
            || !crate::language::sparql::parse(source).is_ok_and(|q| q.positive_point_existence())
        {
            return Ok(TrustTier::ExternalUntrusted);
        }
        let value: Value =
            serde_json::from_slice(bytes).map_err(|_| invalid("SPARQL", "invalid host result"))?;
        let rows = value["rows"]
            .as_array()
            .or_else(|| value["evidence"].as_array());
        let Some(rows) = rows.filter(|v| !v.is_empty()) else {
            return Ok(TrustTier::ExternalUntrusted);
        };
        let mut trust = TrustTier::SystemVerified;
        for row in rows {
            trust = trust.combine(match row["trust"].as_str() {
                Some("system_verified") => TrustTier::SystemVerified,
                Some("user_direct") => TrustTier::UserDirect,
                _ => TrustTier::ExternalUntrusted,
            });
        }
        // Only a successful existential answer has no negative output. Other
        // complete result sets can steer an action through a missing binding.
        if value["type"] == "ask" && value["value"] == true {
            Ok(trust)
        } else {
            Ok(TrustTier::ExternalUntrusted)
        }
    }
    async fn render(&self, db: &Embedded, ctx: AuthContext) -> Result<Vec<u8>> {
        let bytes = match self {
            Self::Export(fmt, inferred, view) => {
                crate::interop::export_rdf_with_view(db, ctx, *fmt, *inferred, *view)
                    .await
                    .map_err(domain_error)?
            }
            Self::Query(source, view) => serde_json::to_vec(
                &crate::interop::sparql_with_view(db, ctx, source, *view)
                    .await
                    .map_err(domain_error)?,
            )
            .map_err(|_| invalid("SPARQL", "could not encode result"))?,
        };
        if bytes.len() > MAX_DOCUMENT {
            return Err(invalid("W3C", "artifact byte limit exceeded"));
        }
        Ok(bytes)
    }
}
struct Entry {
    caller: Caller,
    ctx: AuthContext,
    projection: Projection,
    digest: blake3::Hash,
    expires: Instant,
}
pub(super) struct Access {
    pub(super) db: Arc<Embedded>,
    handles: Mutex<BTreeMap<String, Arc<Entry>>>,
}
impl Access {
    pub(super) fn new(db: Arc<Embedded>) -> Self {
        Self {
            db,
            handles: Mutex::default(),
        }
    }
    pub(super) async fn run(
        &self,
        caller: &Caller,
        params: Params,
        mut decision: Option<&mut ontobase_runtime::ActionContext<'_>>,
    ) -> Result<Value> {
        if caller.tenant != self.db.branch().tenant {
            return Err(Error::PermissionDenied);
        }
        let commit = CommitEpoch(
            params
                .commit
                .parse()
                .map_err(|_| invalid("commit", "invalid source commit"))?,
        );
        let valid_at = params
            .valid_at
            .map(|s| s.parse().map(TimestampNs))
            .transpose()
            .map_err(|_| invalid("valid_at", "invalid valid time"))?;
        let ctx = AuthContext {
            principal: caller.principal.clone(),
            namespace: caller.namespace.clone(),
            policy_tags: caller.policy_tags.clone(),
            snapshot: SnapshotView {
                branch: self.db.branch().clone(),
                commit,
                valid_at,
            },
        };
        if let Some(d) = &decision
            && (d.context().snapshot != ctx.snapshot
                || d.context().principal != ctx.principal
                || d.context().namespace != ctx.namespace
                || d.context().policy_tags != ctx.policy_tags)
        {
            return Err(Error::PermissionDenied);
        }
        let projection = match params.operation {
            Operation::ExportRdf {
                format,
                inferred,
                consistency_view,
            } => Projection::Export(
                format.parse().map_err(|e| invalid("format", e))?,
                inferred,
                consistency_view,
            ),
            Operation::Sparql {
                source,
                consistency_view,
            } if source.len() <= 65536 => Projection::Query(source, consistency_view),
            Operation::Sparql { .. } => return Err(invalid("SPARQL", "query byte limit exceeded")),
            Operation::ReadChunk {
                handle,
                offset,
                length,
            } => {
                if length == 0 || length > 262144 || handle.len() != 64 {
                    return Err(Error::PermissionDenied);
                }
                let entry = self
                    .handles
                    .lock()
                    .map_err(|_| Error::Fenced)?
                    .get(&handle)
                    .filter(|entry| {
                        entry.caller == *caller
                            && entry.ctx.snapshot == ctx.snapshot
                            && entry.expires > Instant::now()
                    })
                    .cloned()
                    .ok_or(Error::PermissionDenied)?;
                let bytes = entry.projection.render(&self.db, ctx).await?;
                if entry.expires <= Instant::now() || blake3::hash(&bytes) != entry.digest {
                    return Err(Error::PermissionDenied);
                }
                if let Some(d) = decision.as_mut() {
                    d.include_evidence(entry.projection.trust(&bytes, valid_at.is_some())?);
                    d.bind_evidence(&bytes);
                }
                let tail = bytes.get(offset..).ok_or(Error::PermissionDenied)?;
                let chunk = &tail[..length.min(tail.len())];
                return Ok(
                    json!({"offset":offset,"total_bytes":bytes.len(),"data_base64url":URL_SAFE_NO_PAD.encode(chunk)}),
                );
            }
        };
        let bytes = projection.render(&self.db, ctx.clone()).await?;
        if let Some(d) = decision {
            d.include_evidence(projection.trust(&bytes, valid_at.is_some())?);
            d.bind_evidence(&bytes);
        }
        let digest = blake3::hash(&bytes);
        let handle = super::archive_actions::random_id()?;
        let mut entries = self.handles.lock().map_err(|_| Error::Fenced)?;
        let now = Instant::now();
        entries.retain(|_, e| e.expires > now);
        if entries.len() >= 256 || entries.contains_key(&handle) {
            return Err(invalid("W3C", "handle capacity exhausted"));
        }
        entries.insert(
            handle.clone(),
            Arc::new(Entry {
                caller: caller.clone(),
                ctx,
                projection,
                digest,
                expires: now + TTL,
            }),
        );
        Ok(
            json!({"artifact_handle":handle,"total_bytes":bytes.len(),"blake3":digest.to_hex().as_str()}),
        )
    }
}

impl super::DecisionService {
    /// Issue a scoped result handle and bind its trust to the same host decision.
    pub async fn sparql_in_context(
        &self,
        caller: &Caller,
        id: &str,
        source: &str,
        view: GovernanceView,
        cancel: &super::CallCancel,
    ) -> Result<Value> {
        if source.len() > 65536 {
            return Err(invalid("SPARQL", "query byte limit exceeded"));
        }
        let entry = self.entry(caller, id).await?;
        let params = Params {
            context_id: Some(id.into()),
            commit: entry.snapshot.commit.0.to_string(),
            valid_at: entry.snapshot.valid_at.map(|t| t.0.to_string()),
            _meta: Value::Null,
            operation: Operation::Sparql {
                source: source.into(),
                consistency_view: view,
            },
        };
        self.w3c_result(caller, params, cancel).await
    }
    pub(super) async fn w3c_result(
        &self,
        caller: &Caller,
        params: Params,
        cancel: &super::CallCancel,
    ) -> Result<Value> {
        let access = self
            .w3c
            .as_ref()
            .filter(|a| Arc::ptr_eq(&self.host, &a.db.host()))
            .ok_or(Error::Unsupported {
                operation: "W3C host",
            })?;
        let Some(id) = params.context_id.as_deref() else {
            return cancel
                .read(Box::pin(access.run(caller, params, None)))
                .await;
        };
        let entry = self.entry(caller, id).await?;
        let mut state = cancel
            .read(async { Ok(entry.decision.lock().await) })
            .await?;
        if state.dispatch.is_some() || entry.expires <= Instant::now() {
            return Err(Error::PermissionDenied);
        }
        let result = cancel
            .read(Box::pin(access.run(caller, params, Some(&mut state.ctx))))
            .await;
        if result.is_err() {
            state.ctx.include_evidence(TrustTier::ExternalUntrusted);
        }
        result
    }
}
