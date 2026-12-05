//! Host-retained raw inputs live outside Fjall. The KV row is one immutable
//! namespace per partition, independent of the sample rate.
use super::*;
use crate::Branch;
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
fn io(e: std::io::Error) -> Error {
    backend("bundle raw input", e)
}
fn check(seq: u64, data: &[u8]) -> Result<()> {
    if data.len() != 25 || data[..8] != seq.to_be_bytes() || data[24] > 1 {
        Err(corrupt("raw stream sample framing"))
    } else {
        Ok(())
    }
}
fn sum(p: &Digest, data: &[u8]) -> Digest {
    let mut hash = blake3::Hasher::new_keyed(p);
    hash.update(data);
    *hash.finalize().as_bytes()
}
fn file(path: &Path, seq: u64) -> PathBuf {
    path.join(format!("{seq:016x}.raw"))
}
/// Host-owned durable raw input. Every acknowledged sample has an immutable
/// sequence number and a checksum bound to its stream partition.
pub struct RawInputDirectory(PathBuf);
impl RawInputDirectory {
    pub fn new(root: &Path) -> Self {
        Self(root.to_owned())
    }
    fn dir(&self, p: &Digest) -> PathBuf {
        self.0.join(blake3::Hash::from(*p).to_hex().as_str())
    }
    pub fn read(&self, p: &Digest, seq: u64) -> Result<Option<Bytes>> {
        read(&self.dir(p), p, seq)
    }
    pub fn acknowledge(&self, p: &Digest, seq: u64, data: &[u8]) -> Result<()> {
        install(&self.dir(p), p, seq, data)
    }
}
fn read(dir: &Path, p: &Digest, seq: u64) -> Result<Option<Bytes>> {
    let f = match File::open(file(dir, seq)) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io(e)),
    };
    let mut raw = Vec::new();
    f.take(58).read_to_end(&mut raw).map_err(io)?;
    let (v, h) = raw
        .split_first_chunk::<25>()
        .ok_or_else(|| corrupt("short raw input"))?;
    check(seq, v)?;
    if sum(p, v) != h {
        return Err(corrupt("raw input checksum"));
    }
    Ok(Some(Bytes::copy_from_slice(v)))
}
fn install(dir: &Path, p: &Digest, seq: u64, b: &[u8]) -> Result<()> {
    check(seq, b)?;
    if let Some(prior) = read(dir, p, seq)? {
        return if prior.as_ref() == b {
            sync_hierarchy(dir)
        } else {
            Err(Error::IdempotencyConflict)
        };
    }
    fs::create_dir_all(dir).map_err(io)?;
    let absolute = fs::canonicalize(dir).map_err(io)?;
    let mut tmp = tempfile::NamedTempFile::new_in(&absolute).map_err(io)?;
    tmp.write_all(b)
        .and_then(|_| tmp.write_all(&sum(p, b)))
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(io)?;
    match tmp.persist_noclobber(file(&absolute, seq)) {
        Ok(_) => {}
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
            if read(dir, p, seq)?.as_deref() != Some(b) {
                return Err(Error::IdempotencyConflict);
            }
        }
        Err(e) => return Err(io(e.error)),
    }
    sync_hierarchy(dir)
}
fn sync_hierarchy(dir: &Path) -> Result<()> {
    let _ = dir;
    #[cfg(unix)]
    {
        for ancestor in dir.ancestors().take(3) {
            File::open(ancestor)
                .and_then(|f| f.sync_all())
                .map_err(io)?;
        }
    }
    Ok(())
}
impl LocalStorage {
    fn partition_dir(&self, namespace: &Digest, p: &Digest) -> PathBuf {
        self.bundle_dir
            .join("stream-input")
            .join(blake3::keyed_hash(namespace, p).to_hex().as_str())
    }
    fn stream_branch(&self, v: &BranchVersion) -> Result<Arc<Branch>> {
        let b = self.active_branch(&v.branch)?;
        let current = b.version()?;
        if current.generation != v.generation || current.schema != v.schema {
            return Err(Error::Fenced);
        }
        Ok(b)
    }
    pub(crate) fn load_stream_input(
        &self,
        v: &BranchVersion,
        p: Digest,
        seq: u64,
    ) -> Result<Option<Bytes>> {
        let branch = self.stream_branch(v)?;
        let key = [branch.scope.as_slice(), &p].concat();
        let Some(ns) = self
            .bundle_streams
            .get(key)
            .map_err(|e| backend("stream input partition", e))?
        else {
            return Ok(None);
        };
        read(
            &self.partition_dir(&crate::record::fixed(&ns)?, &p),
            &p,
            seq,
        )
    }
    pub(crate) fn save_stream_input(
        &self,
        v: &BranchVersion,
        p: Digest,
        seq: u64,
        record: &[u8],
    ) -> Result<()> {
        let _guard = self.writer()?;
        let branch = self.stream_branch(v)?;
        let key = [branch.scope.as_slice(), &p].concat();
        let id = self
            .bundle_streams
            .get(&key)
            .map_err(|e| backend("stream input partition", e))?;
        let ns = match &id {
            None => digest(&[b"live/input/1".as_slice(), &key].concat()),
            Some(n) => crate::record::fixed(n)?,
        };
        let dir = self.partition_dir(&ns, &p);
        if seq > 0 && read(&dir, &p, seq - 1)?.is_none() {
            return Err(corrupt("stream input lacks its predecessor"));
        }
        install(&dir, &p, seq, record)?;
        if id.is_none() {
            let mut b = self.batch();
            b.insert(&self.bundle_streams, key, ns.as_slice());
            crate::persist(b)?;
        }
        Ok(())
    }
    pub(super) fn capture_streams(
        &self,
        scope: &[u8; 10],
        limit: u64,
    ) -> Result<BTreeMap<Digest, Vec<Bytes>>> {
        let mut out = BTreeMap::new();
        let mut size = 0u64;
        for row in self.bundle_streams.prefix(scope) {
            let (k, id) = row
                .into_inner()
                .map_err(|e| backend("capture stream partitions", e))?;
            let p = crate::record::fixed(&k[10..])?;
            let dir = self.partition_dir(&crate::record::fixed(&id)?, &p);
            let mut count = 0u64;
            for entry in fs::read_dir(&dir).map_err(io)? {
                let entry = entry.map_err(io)?;
                let path = entry.path();
                if path.extension().is_none_or(|s| s != "raw") {
                    continue;
                }
                count = count
                    .checked_add(1)
                    .ok_or_else(|| corrupt("too many raw inputs"))?;
                size = size
                    .checked_add(74)
                    .filter(|v| *v <= limit)
                    .ok_or_else(|| invalid("bundle", "raw input exceeds byte limit"))?;
            }
            let mut records = Vec::new();
            for seq in 0..count {
                records.push(
                    read(&dir, &p, seq)?
                        .ok_or_else(|| corrupt("non-contiguous raw stream archive"))?,
                );
            }
            out.insert(p, records);
        }
        Ok(out)
    }
    pub(super) fn stage_streams(
        &self,
        scope: &[u8; 10],
        ns: &Digest,
        rows: &BTreeMap<Digest, Vec<&[u8]>>,
        batch: &mut crate::Batch,
    ) -> Result<()> {
        for (p, records) in rows {
            let dir = self.partition_dir(ns, p);
            for (i, b) in records.iter().enumerate() {
                install(&dir, p, i as u64, b)?;
            }
            batch.insert(
                &self.bundle_streams,
                [scope.as_slice(), p].concat(),
                ns.as_slice(),
            );
        }
        Ok(())
    }
}
use std::sync::Arc;

pub(super) fn verify_checkpoint<T: AsRef<[u8]>>(p: &Digest, rows: &[T], cp: &[u8]) -> Result<()> {
    let mut r = Cursor(cp);
    let revision = u64::from_be_bytes(r.array()?);
    let cursor = r.take(43)?;
    let expected = r.array::<32>()?;
    r.take(8)?;
    if !r.0.is_empty()
        || cursor[0] != 1
        || int(&cursor[9..17])? != revision
        || int(&cursor[1..9])? > revision
        || revision >= rows.len() as u64
    {
        return Err(corrupt(
            "stream checkpoint does not belong to retained input",
        ));
    }
    let mut hash = *p;
    for (i, data) in rows.iter().enumerate().take(revision as usize + 1) {
        check(i as u64, data.as_ref())?;
        hash = *blake3::keyed_hash(&hash, data.as_ref()).as_bytes();
    }
    if hash != expected {
        return Err(corrupt("stream checkpoint/input digest mismatch"));
    }
    Ok(())
}
