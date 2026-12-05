//! Archive already-authorized projections and immutable raw samples. All paths are backend-owned.
use super::{MAX_ROWS, encode, load, project};
use crate::{backend, corrupt, invalid, missing};
use arrow_array::{ArrayRef, Int64Array, RecordBatch, UInt64Array};
use arrow_buffer::Buffer;
use arrow_schema::{DataType, Field, Schema};
use ontobase_traits::Result;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ArchiveScope {
    pub(super) tenant: u16,
    pub(super) branch: Arc<str>,
    pub(super) generation: u64,
    pub(super) epoch: u64,
    pub(super) schema: u64,
    /// The exporting security evaluator's frozen authorization domain.
    pub(super) domain: [u8; 32],
}
impl ArchiveScope {
    fn fingerprint(&self) -> blake3::Hash {
        let mut h = blake3::Hasher::new();
        h.update(b"OntoBase/episode-scope/1\0");
        h.update(&self.tenant.to_be_bytes());
        h.update(&(self.branch.len() as u64).to_be_bytes());
        h.update(self.branch.as_bytes());
        h.update(&self.generation.to_be_bytes());
        h.update(&self.epoch.to_be_bytes());
        h.update(&self.schema.to_be_bytes());
        h.update(&self.domain);
        h.finalize()
    }
    /// Derive the cache and archive scope from the host's authorized lake projection.
    pub fn from_projection(p: &ontobase_traits::LakeProjection) -> Self {
        Self {
            tenant: p.source.branch.tenant.0,
            branch: p.source.branch.name.clone(),
            generation: p.source.generation,
            epoch: p.source.head.0,
            schema: p.source.schema.0,
            domain: p.domain,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpisodeRef {
    scope: ArchiveScope,
    digest: [u8; 32],
    hot_until: i64,
}
impl EpisodeRef {
    /// Stable descriptor for the calling catalog's atomic manifest publication.
    pub fn manifest_bytes(&self) -> [u8; 73] {
        let mut b = [0; 73];
        b[0] = 1;
        b[1..33].copy_from_slice(self.scope.fingerprint().as_bytes());
        b[33..65].copy_from_slice(&self.digest);
        b[65..].copy_from_slice(&self.hot_until.to_be_bytes());
        b
    }
    /// The digest must come from the authorized, pinned catalog generation, including on restart.
    pub fn from_manifest(
        authorized: &ArchiveScope,
        bytes: &[u8],
        digest: blake3::Hash,
    ) -> Result<Self> {
        if bytes.len() != 73 || bytes[0] != 1 || blake3::hash(bytes) != digest {
            return Err(corrupt("episode manifest digest or wire format"));
        }
        if &bytes[1..33] != authorized.fingerprint().as_bytes() {
            return Err(missing("episode", "unavailable"));
        }
        Ok(Self {
            scope: authorized.clone(),
            digest: bytes[33..65]
                .try_into()
                .map_err(|_| corrupt("episode digest"))?,
            hot_until: i64::from_be_bytes(
                bytes[65..]
                    .try_into()
                    .map_err(|_| corrupt("episode expiry"))?,
            ),
        })
    }
    pub fn digest(&self) -> [u8; 32] {
        self.digest
    }
    pub fn hot_until(&self) -> i64 {
        self.hot_until
    }
}
type Cache = BTreeMap<(ArchiveScope, [u8; 32]), (i64, Buffer)>;
pub struct EpisodeArchive {
    directory: PathBuf,
    hot: Mutex<Cache>,
}
pub struct PinnedEpisode {
    blob: Buffer,
    digest: blake3::Hash,
}
impl PinnedEpisode {
    pub fn project(&self, columns: &[&str]) -> Result<Vec<RecordBatch>> {
        project(&self.blob, self.digest, columns)
    }
}
impl EpisodeArchive {
    pub fn open(directory: &Path) -> Result<Self> {
        fs::create_dir_all(directory).map_err(|e| backend("open episode archive", e))?;
        Ok(Self {
            directory: directory.into(),
            hot: Mutex::new(BTreeMap::new()),
        })
    }
    fn path(&self, digest: blake3::Hash) -> PathBuf {
        self.directory.join(format!("{}.vortex", digest.to_hex()))
    }
    /// Returns a descriptor only after immutable file persistence. The caller publishes the
    /// descriptor through its catalog CAS. Hot TTL never disposes of an immutable archive.
    pub fn store(
        &self,
        scope: ArchiveScope,
        hot_until: i64,
        batches: &[RecordBatch],
    ) -> Result<EpisodeRef> {
        let bytes = encode(batches)?;
        let digest = blake3::hash(&bytes);
        let path = self.path(digest);
        let mut tmp = tempfile::NamedTempFile::new_in(&self.directory)
            .map_err(|e| backend("create episode", e))?;
        tmp.write_all(&bytes)
            .and_then(|()| tmp.as_file().sync_all())
            .map_err(|e| backend("sync episode", e))?;
        match tmp.persist_noclobber(&path) {
            Ok(_) => {
                #[cfg(unix)]
                fs::File::open(&self.directory)
                    .and_then(|f| f.sync_all())
                    .map_err(|e| backend("sync episode directory", e))?;
            }
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(backend("persist episode", e.error)),
        }
        let data = load(&path)?;
        if blake3::hash(&data) != digest {
            return Err(corrupt("episode content mismatch"));
        }
        self.hot
            .lock()
            .map_err(|_| corrupt("episode cache lock"))?
            .insert((scope.clone(), *digest.as_bytes()), (hot_until, data));
        Ok(EpisodeRef {
            scope,
            digest: *digest.as_bytes(),
            hot_until,
        })
    }
    /// The backend resolves the descriptor from a pinned source manifest. Both the authorization
    /// domain and MVCC source must equal that independently obtained for this read.
    pub fn pin(
        &self,
        authorized: &ArchiveScope,
        reference: &EpisodeRef,
        now: i64,
    ) -> Result<PinnedEpisode> {
        if authorized != &reference.scope {
            return Err(missing("episode", "unavailable"));
        }
        let digest = blake3::Hash::from_bytes(reference.digest);
        let mut cache = self.hot.lock().map_err(|_| corrupt("episode cache lock"))?;
        cache.retain(|_, (until, _)| *until > now);
        let hit = cache
            .get(&(authorized.clone(), reference.digest))
            .map(|(_, b)| b.clone());
        drop(cache);
        let blob = match hit {
            Some(v) => v,
            None => load(&self.path(digest))?,
        };
        if blake3::hash(&blob) != digest {
            return Err(corrupt("episode content mismatch"));
        }
        Ok(PinnedEpisode { blob, digest })
    }
    pub fn evict_expired(&self, now: i64) -> Result<usize> {
        let mut cache = self.hot.lock().map_err(|_| corrupt("episode cache lock"))?;
        let n = cache.len();
        cache.retain(|_, (until, _)| *until > now);
        Ok(n - cache.len())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawSample {
    pub seq: u64,
    pub at_ns: i64,
    pub value: i64,
}
/// Encode a bounded contiguous portion of one durable input tape. A replay of an identical
/// sequence number is coalesced; a conflicting replay, gap or time inversion fails closed.
pub fn telemetry(
    stream: u64,
    first: u64,
    input: impl IntoIterator<Item = RawSample>,
) -> Result<Vec<RecordBatch>> {
    let mut rows = BTreeMap::new();
    for s in input {
        if s.seq < first || rows.insert(s.seq, s).is_some_and(|previous| previous != s) {
            return Err(invalid("raw telemetry", "inconsistent replay"));
        }
        if rows.len() > super::MAX_FILE / 32 {
            return Err(invalid("raw telemetry", "archive exceeds byte budget"));
        }
    }
    let mut expected = first;
    let mut last = None;
    let mut chunks = Vec::new();
    let mut buf = Vec::new();
    for s in rows.into_values() {
        if s.seq != expected || last.is_some_and(|t| t >= s.at_ns) {
            return Err(invalid("raw telemetry", "gap or unordered event time"));
        }
        last = Some(s.at_ns);
        buf.push(s);
        if buf.len() == MAX_ROWS {
            chunks.push(raw_batch(stream, &buf)?);
            buf.clear();
        }
        // A final sample may have sequence u64::MAX. No larger key can follow.
        expected = expected.saturating_add(1);
    }
    if !buf.is_empty() || chunks.is_empty() {
        chunks.push(raw_batch(stream, &buf)?);
    }
    Ok(chunks)
}
fn raw_batch(stream: u64, rows: &[RawSample]) -> Result<RecordBatch> {
    let schema = Schema::new(vec![
        Field::new("stream_id", DataType::UInt64, false),
        Field::new("sample_seq", DataType::UInt64, false),
        Field::new("event_ns", DataType::Int64, false),
        Field::new("reading", DataType::Int64, false),
    ]);
    let arrays: Vec<ArrayRef> = vec![
        Arc::new(UInt64Array::from(vec![stream; rows.len()])),
        Arc::new(UInt64Array::from_iter_values(rows.iter().map(|r| r.seq))),
        Arc::new(Int64Array::from_iter_values(rows.iter().map(|r| r.at_ns))),
        Arc::new(Int64Array::from_iter_values(rows.iter().map(|r| r.value))),
    ];
    RecordBatch::try_new(Arc::new(schema), arrays).map_err(|e| backend("telemetry batch", e))
}
