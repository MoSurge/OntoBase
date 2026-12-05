//! Scoped, immutable lake downloads and native standard-reader delivery for trusted local hosts.
use super::{B64, ROOT_BYTES, TTL, bound, invalid};
use base64::Engine;
use ontobase_runtime::{LakeFiles, OntoBase};
use ontobase_traits::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
    time::Instant,
};
const LIMITS: BundleLimits = BundleLimits {
    max_objects: 4096,
    max_bytes: 512 << 20,
    max_chunk_bytes: 256 << 10,
};
const SESSION_BYTES: u64 = 768 << 20;
struct Entry {
    pin: Arc<LakeFiles>,
    ctx: AuthContext,
    expires: Instant,
    bytes: u64,
}
pub(super) struct LakeHandles {
    sessions: Mutex<BTreeMap<String, Entry>>,
    opening: tokio::sync::Semaphore,
}
impl Default for LakeHandles {
    fn default() -> Self {
        Self {
            sessions: Default::default(),
            opening: tokio::sync::Semaphore::new(1),
        }
    }
}

fn valid_component(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|digit| matches!(digit.as_bytes(), [b'1'..=b'9']));
    !part.is_empty()
        && !part.ends_with('.')
        && !device
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 256 && name.split('/').all(valid_component)
}
fn inventory(pin: &LakeFiles) -> Result<(u64, Vec<Value>)> {
    let mut size = 0u64;
    let mut entries = Vec::new();
    for f in pin.files() {
        if !valid_name(&f.name) {
            return Err(invalid("lake directory", "invalid file name"));
        }
        size = size
            .checked_add(f.length)
            .filter(|s| *s <= LIMITS.max_bytes)
            .ok_or_else(|| invalid("lake directory", "size limit exceeded"))?;
        entries.push(json!({"name":f.name,"object":blake3::Hash::from_bytes(f.digest).to_hex().as_str(),"length":f.length.to_string()}));
    }
    Ok((size, entries))
}

impl LakeHandles {
    pub(super) async fn open(&self, host: &OntoBase, ctx: &AuthContext) -> Result<Value> {
        let _opening = self
            .opening
            .try_acquire()
            .map_err(|_| invalid("lake handles", "capacity exceeded"))?;
        let max_bytes = {
            let mut s = self.sessions.lock().map_err(|_| Error::Fenced)?;
            s.retain(|_, e| e.expires > Instant::now());
            let retained: u64 = s.values().map(|e| e.bytes).sum();
            if s.len() >= 32 || retained >= SESSION_BYTES {
                return Err(invalid("lake handles", "capacity exceeded"));
            }
            LIMITS.max_bytes.min(SESSION_BYTES - retained)
        };
        let pin = Arc::new(
            host.open_lake_files(
                ctx,
                LakeLayout::Portable,
                BundleLimits {
                    max_bytes,
                    ..LIMITS
                },
            )
            .await?,
        );
        let (size, files) = inventory(&pin)?;
        let directory_bytes = serde_json::to_vec(&files)
            .map_err(|_| invalid("lake directory", "could not encode file inventory"))?;
        if directory_bytes.len() > ROOT_BYTES {
            return Err(invalid("lake directory", "directory exceeds wire limit"));
        }
        let mut nonce = [0; 32];
        getrandom::fill(&mut nonce)
            .map_err(|_| invalid("lake handle", "OS randomness unavailable"))?;
        let handle = format!("lake_{}", B64.encode(nonce));
        let root = blake3::Hash::from_bytes(pin.publication().root).to_hex();
        let mut sessions = self.sessions.lock().map_err(|_| Error::Fenced)?;
        let now = Instant::now();
        sessions.retain(|_, s| s.expires > now);
        let retained: u64 = sessions.values().map(|s| s.bytes).sum();
        if sessions.len() >= 32
            || size > SESSION_BYTES.saturating_sub(retained)
            || sessions.contains_key(&handle)
        {
            return Err(invalid("lake handles", "capacity exceeded"));
        }
        sessions.insert(
            handle.clone(),
            Entry {
                pin,
                ctx: ctx.clone(),
                expires: now + TTL,
                bytes: size,
            },
        );
        Ok(json!({"handle":handle,"root":root.as_str(),"files":files}))
    }
    pub(super) async fn read(
        &self,
        host: &OntoBase,
        ctx: &AuthContext,
        handle: &str,
        object: &str,
        offset: u64,
        length: u32,
    ) -> Result<Value> {
        let pin = self
            .sessions
            .lock()
            .map_err(|_| Error::Fenced)?
            .get(handle)
            .filter(|e| e.expires > Instant::now() && bound(ctx, &e.ctx))
            .map(|e| e.pin.clone())
            .ok_or(Error::PermissionDenied)?;
        let id = blake3::Hash::from_hex(object).map_err(|_| Error::PermissionDenied)?;
        let bytes = host
            .read_lake_chunk(ctx, &pin, *id.as_bytes(), offset, length)
            .await?;
        Ok(json!({"data":B64.encode(bytes)}))
    }
    pub(super) fn close(&self, ctx: &AuthContext, handle: &str) -> Result<Value> {
        let mut s = self.sessions.lock().map_err(|_| Error::Fenced)?;
        if s.get(handle).is_none_or(|s| !bound(ctx, &s.ctx)) {
            return Err(Error::PermissionDenied);
        }
        s.remove(handle);
        Ok(json!({}))
    }
}
fn file_error(_: std::io::Error) -> Error {
    invalid("lake directory", "local file operation failed")
}
fn uri(path: &Path) -> Result<String> {
    use std::fmt::Write;
    let s = path
        .to_str()
        .ok_or_else(|| invalid("lake directory", "local path must be UTF-8"))?;
    let local = s.strip_prefix(r"\\?\").unwrap_or(s).replace('\\', "/");
    let mut uri = String::from("file://");
    if !local.starts_with('/') {
        uri.push('/');
    }
    for b in local.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
            uri.push(char::from(b));
        } else {
            write!(uri, "%{b:02X}").map_err(|_| invalid("lake URI", "encoding error"))?;
        }
    }
    Ok(uri)
}
#[cfg(unix)]
fn sync_dirs(root: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_dirs(&entry.path())?;
        }
    }
    fs::File::open(root)?.sync_all()
}

/// Deliver a verified, native-URI Iceberg snapshot to a destination chosen by a trusted CLI/SDK host.
pub async fn export(
    host: &OntoBase,
    ctx: &AuthContext,
    path: &Path,
    control: &ActionControl,
) -> Result<Value> {
    control.check()?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(file_error)?;
    let file = path
        .file_name()
        .ok_or_else(|| invalid("lake directory", "expected a new directory"))?;
    let dest = parent.join(file);
    if dest.try_exists().map_err(file_error)? {
        return Err(invalid("lake directory", "destination exists"));
    }
    let pin = host
        .open_lake_files(ctx, LakeLayout::LocalFileUri(uri(&dest)?), LIMITS)
        .await?;
    let (size, files) = inventory(&pin)?;
    let staging = tempfile::Builder::new()
        .prefix(".ontobase-lake-")
        .tempdir_in(&parent)
        .map_err(file_error)?;
    for entry in pin.files() {
        let out = staging.path().join(&entry.name);
        fs::create_dir_all(
            out.parent()
                .ok_or_else(|| invalid("lake file", "invalid name"))?,
        )
        .map_err(file_error)?;
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(out)
            .map_err(file_error)?;
        let mut hash = blake3::Hasher::new();
        let mut offset = 0;
        while offset < entry.length {
            control.check()?;
            let n = (entry.length - offset).min(LIMITS.max_chunk_bytes.into()) as u32;
            let b = host
                .read_lake_chunk(ctx, &pin, entry.digest, offset, n)
                .await?;
            hash.update(&b);
            f.write_all(&b).map_err(file_error)?;
            offset += u64::from(n);
        }
        if hash.finalize().as_bytes() != &entry.digest {
            return Err(invalid("lake file", "content digest mismatch"));
        }
        f.sync_all().map_err(file_error)?;
    }
    #[cfg(unix)]
    sync_dirs(staging.path()).map_err(file_error)?;
    control.check()?;
    fs::rename(staging.path(), &dest).map_err(file_error)?;
    #[cfg(unix)]
    fs::File::open(&parent)
        .and_then(|dir| dir.sync_all())
        .map_err(file_error)?;
    Ok(
        json!({"root":blake3::Hash::from_bytes(pin.publication().root).to_hex().as_str(),"files":files.len(),"bytes":size}),
    )
}
