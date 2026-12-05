//! Host-scoped archive sessions shared by trusted local clients and opted-in MCP servers.
use crate::invalid;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ontobase_runtime::OntoBase;
use ontobase_traits::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub mod directory;
pub mod lake_files;
mod root;

const ROOT_BYTES: usize = 512 * 1024;
const LIMITS: BundleLimits = BundleLimits {
    max_objects: 4096,
    max_bytes: 16 << 30,
    max_chunk_bytes: 256 << 10,
};
const TTL: Duration = Duration::from_secs(300);
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    ExportLake {},
    InspectLake {},
    OpenLakeFiles {},
    ExportBundle {},
    BeginImport {
        root: String,
        key: Option<String>,
    },
    ReadChunk {
        handle: String,
        object: String,
        offset: u64,
        length: u32,
    },
    StageChunk {
        handle: String,
        object: String,
        offset: u64,
        data: String,
    },
    ImportBundle {
        handle: String,
        key: String,
    },
    Close {
        handle: String,
    },
}
impl Operation {
    pub fn may_commit(&self) -> bool {
        matches!(self, Self::ExportLake {} | Self::ImportBundle { .. })
    }
}
struct Artifact {
    ctx: AuthContext,
    version: BranchVersion,
    manifest: BundleManifest,
    expires: Instant,
    restore: bool,
}
#[derive(Default)]
pub struct Archives {
    lake_handles: lake_files::LakeHandles,
    handles: Mutex<BTreeMap<String, Arc<Artifact>>>,
}
fn decode64(value: &str, max: usize) -> Result<Vec<u8>> {
    if value.len() > (max * 4).div_ceil(3) {
        return Err(invalid("artifact", "exceeds byte limit"));
    }
    B64.decode(value)
        .map_err(|_| invalid("artifact", "invalid base64url"))
}
fn bound(a: &AuthContext, b: &AuthContext) -> bool {
    a.snapshot == b.snapshot
        && a.principal == b.principal
        && a.namespace == b.namespace
        && a.policy_tags == b.policy_tags
}
impl Archives {
    pub(crate) async fn run_bound_lake(
        &self,
        host: &OntoBase,
        ctx: &AuthContext,
        expected: &BranchVersion,
        control: &ActionControl,
    ) -> Result<Value> {
        let published = host
            .export_lake_bound(ctx, expected, ReasoningBudget::default(), control)
            .await?;
        Ok(lake_receipt(published))
    }
    fn issue(&self, artifact: Artifact) -> Result<String> {
        let mut key = [0; 32];
        getrandom::fill(&mut key).map_err(|_| invalid("artifact", "OS random unavailable"))?;
        let mut handles = self.handles.lock().map_err(|_| Error::Fenced)?;
        handles.retain(|_, a| a.expires > Instant::now());
        let id = B64.encode(key);
        if handles.len() >= 32 || handles.contains_key(&id) {
            return Err(invalid("artifact", "capacity exhausted"));
        }
        handles.insert(id.clone(), Arc::new(artifact));
        Ok(id)
    }
    fn lookup(&self, ctx: &AuthContext, handle: &str) -> Result<Arc<Artifact>> {
        let handles = self.handles.lock().map_err(|_| Error::Fenced)?;
        handles
            .get(handle)
            .filter(|a| a.expires > Instant::now() && bound(ctx, &a.ctx))
            .cloned()
            .ok_or(Error::PermissionDenied)
    }
    pub(crate) async fn validate_restore_handle(
        &self,
        host: &OntoBase,
        ctx: &AuthContext,
        handle: &str,
    ) -> Result<[u8; 32]> {
        host.security()
            .authorize_bundle(ctx, BundlePermission::Restore)
            .await?;
        let a = self.lookup(ctx, handle)?;
        if !a.restore || host.catalog().branch_version(&ctx.snapshot.branch).await? != a.version {
            return Err(Error::Fenced);
        }
        Ok(a.manifest.root)
    }
    pub async fn run(
        &self,
        host: &OntoBase,
        ctx: &AuthContext,
        request: Operation,
        control: &ActionControl,
    ) -> Result<Value> {
        control.check()?;
        if ctx.snapshot.valid_at.is_some() {
            return Err(invalid("archive", "requires an all-history snapshot"));
        }
        match &request {
            Operation::OpenLakeFiles {} => return self.lake_handles.open(host, ctx).await,
            Operation::ReadChunk {
                handle,
                object,
                offset,
                length,
            } if handle.starts_with("lake_") => {
                return self
                    .lake_handles
                    .read(host, ctx, handle, object, *offset, *length)
                    .await;
            }
            Operation::Close { handle } if handle.starts_with("lake_") => {
                return self.lake_handles.close(ctx, handle);
            }
            _ => {}
        }
        if matches!(
            request,
            Operation::ExportLake {} | Operation::InspectLake {}
        ) {
            let publication = if matches!(request, Operation::ExportLake {}) {
                host.export_lake_controlled(ctx, ReasoningBudget::default(), control)
                    .await?
            } else {
                host.inspect_lake(ctx).await?
            };
            return Ok(lake_receipt(publication));
        }
        let store = host.storage();
        let permission = match request {
            Operation::ExportBundle {} | Operation::ReadChunk { .. } => BundlePermission::Export,
            Operation::Close { ref handle } => {
                self.lookup(ctx, handle)?;
                self.handles
                    .lock()
                    .map_err(|_| Error::Fenced)?
                    .remove(handle);
                return Ok(json!({}));
            }
            _ => BundlePermission::Restore,
        };
        // Authorize before consulting branch existence, and recheck the current head's grants.
        host.security().authorize_bundle(ctx, permission).await?;
        let current = host.catalog().branch_version(&ctx.snapshot.branch).await?;
        let mut now = ctx.clone();
        now.snapshot.commit = current.head;
        host.security().authorize_bundle(&now, permission).await?;
        match request {
            Operation::ExportBundle {} | Operation::BeginImport { .. } => {
                let (manifest, restore) = if let Operation::BeginImport { root, key } = request {
                    let manifest = root::decode(&decode64(&root, ROOT_BYTES)?)?;
                    if manifest.source.branch.tenant != current.branch.tenant {
                        return Err(Error::PermissionDenied);
                    }
                    if let Some(key) = key {
                        let mut original = current.clone();
                        original.head = ctx.snapshot.commit;
                        original.schema = host
                            .catalog()
                            .read_manifest(&current.branch, Some(original.head))
                            .await?
                            .schema;
                        let request = receipt_key(ctx, &key)?;
                        if let Some(s) = store
                            .lookup_bundle_import(&original, manifest.root, &request)
                            .await?
                        {
                            return Ok(json!({"receipt":receipt(s.commit,manifest.root)}));
                        }
                    }
                    if ctx.snapshot.commit != current.head {
                        return Err(Error::Fenced);
                    }
                    (manifest, true)
                } else {
                    if ctx.snapshot.commit != current.head {
                        return Err(Error::Fenced);
                    }
                    (store.export_bundle(&current, LIMITS).await?, false)
                };
                manifest.verify_root(LIMITS, |bytes| *blake3::hash(bytes).as_bytes())?;
                let bytes = manifest.root_contents(LIMITS)?;
                if bytes.len() > ROOT_BYTES {
                    return Err(invalid("artifact", "directory exceeds wire limit"));
                }
                let encoded = B64.encode(bytes);
                let handle = self.issue(Artifact {
                    ctx: ctx.clone(),
                    version: current,
                    manifest,
                    restore,
                    expires: Instant::now() + TTL,
                })?;
                Ok(json!({"handle":handle,"root":encoded}))
            }
            Operation::ReadChunk {
                handle,
                object,
                offset,
                length,
            } => {
                let a = self.lookup(ctx, &handle)?;
                if a.restore || a.version.generation != current.generation {
                    return Err(Error::PermissionDenied);
                }
                let object = descriptor(&a.manifest, &object)?;
                if length == 0
                    || length > LIMITS.max_chunk_bytes
                    || offset
                        .checked_add(length.into())
                        .is_none_or(|n| n > object.length)
                {
                    return Err(invalid("chunk", "range outside object"));
                }
                let data = store
                    .read_bundle_chunk(&a.version, object, offset, length)
                    .await?;
                if data.len() != length as usize {
                    return Err(invalid("chunk", "incomplete backend read"));
                }
                Ok(json!({"data":B64.encode(data)}))
            }
            Operation::StageChunk {
                handle,
                object,
                offset,
                data,
            } => {
                let a = self.lookup(ctx, &handle)?;
                if !a.restore || a.version != current {
                    return Err(Error::Fenced);
                }
                let descriptor = descriptor(&a.manifest, &object)?;
                let data = decode64(&data, LIMITS.max_chunk_bytes as usize)?;
                if offset
                    .checked_add(data.len() as u64)
                    .is_none_or(|end| end > descriptor.length)
                {
                    return Err(invalid("chunk", "range outside object"));
                }
                store
                    .stage_bundle_chunk(
                        &a.version,
                        &a.manifest,
                        BundleChunk {
                            digest: descriptor.digest,
                            offset,
                            bytes: data.into(),
                        },
                        LIMITS,
                    )
                    .await?;
                Ok(json!({}))
            }
            Operation::ImportBundle { handle, key } => {
                if key.is_empty() || key.len() > 256 {
                    return Err(invalid("key", "expected 1..=256 bytes"));
                }
                let a = self.lookup(ctx, &handle)?;
                if !a.restore || current.generation != a.version.generation {
                    return Err(Error::PermissionDenied);
                }
                let request = receipt_key(ctx, &key)?;
                if let Some(replayed) = store
                    .lookup_bundle_import(&a.version, a.manifest.root, &request)
                    .await?
                {
                    return Ok(receipt(replayed.commit, a.manifest.root));
                }
                if a.version != current {
                    return Err(Error::Fenced);
                }
                control.check()?;
                let lease = store
                    .acquire_write_lease(&a.version, control.remaining().min(TTL))
                    .await?;
                let snapshot = store
                    .import_bundle_controlled(
                        &a.version,
                        &a.manifest,
                        LIMITS,
                        &lease,
                        &request,
                        control,
                    )
                    .await?;
                Ok(receipt(snapshot.commit, a.manifest.root))
            }
            _ => Err(invalid("archive", "invalid operation")),
        }
    }
}
pub(crate) fn lake_receipt(publication: LakePublication) -> Value {
    let s = publication.snapshots;
    json!({"root":blake3::Hash::from_bytes(publication.root).to_hex().as_str(),
           "commit":publication.source.head.0.to_string(),"objects_shredded":s.objects.to_string(),
           "facts_stated":s.stated_facts.to_string(),"facts_inferred":s.inferred_facts.to_string()})
}
fn receipt(commit: CommitEpoch, root: [u8; 32]) -> Value {
    json!({"commit":commit.0.to_string(),"root":blake3::Hash::from_bytes(root).to_hex().as_str()})
}
fn receipt_key(ctx: &AuthContext, key: &str) -> Result<String> {
    if key.is_empty() || key.len() > 256 {
        return Err(invalid("key", "expected 1..=256 bytes"));
    }
    let mut h = blake3::Hasher::new_derive_key("OntoBase public archive restore receipt v1");
    for field in [&*ctx.principal, &*ctx.namespace, key] {
        h.update(&(field.len() as u64).to_be_bytes());
        h.update(field.as_bytes());
    }
    Ok(h.finalize().to_hex().to_string())
}
fn descriptor<'a>(manifest: &'a BundleManifest, hex: &str) -> Result<&'a BundleObject> {
    let id = blake3::Hash::from_hex(hex).map_err(|_| Error::PermissionDenied)?;
    manifest
        .objects
        .iter()
        .find(|o| o.digest == *id.as_bytes())
        .ok_or(Error::PermissionDenied)
}
