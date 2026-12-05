//! Immutable files and their small, WAL-backed publication receipts.
use crate::{backend, corrupt, missing, persist};
use fjall::{Database, Keyspace, PersistMode};
use ontobase_segment::{content_id, inspect, verify};
use ontobase_traits::*;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub(crate) struct SegmentFiles {
    dir: PathBuf,
    receipts: Keyspace,
    // Read compatibility for segments registered before ADR-009.
    legacy: Keyspace,
}

fn file_error(e: io::Error) -> Error {
    backend("segment file", e)
}
fn hex(id: SegmentId) -> String {
    blake3::Hash::from_bytes(id.0).to_hex().to_string()
}
fn checked(segment: &UnifiedSegment) -> Result<()> {
    verify(segment).map_err(|e| backend("verify segment v1", e))
}

impl SegmentFiles {
    pub(crate) fn new(dir: PathBuf, receipts: Keyspace, legacy: Keyspace) -> Result<Self> {
        fs::create_dir_all(&dir).map_err(file_error)?;
        #[cfg(unix)]
        if let Some(parent) = dir.parent() {
            File::open(parent)
                .and_then(|f| f.sync_all())
                .map_err(file_error)?;
        }
        Ok(Self {
            dir: dir.canonicalize().map_err(file_error)?,
            receipts,
            legacy,
        })
    }
    fn path(&self, id: SegmentId) -> PathBuf {
        self.dir.join(format!("{}.oseg", hex(id)))
    }

    fn receipt(segment: &UnifiedSegment, format: u8) -> Result<Vec<u8>> {
        let mut out = vec![format];
        out.extend(segment.node_count.to_be_bytes());
        out.extend((segment.contents.len() as u64).to_be_bytes());
        if format == 1 {
            let header = inspect(&segment.contents).map_err(|e| backend("inspect segment", e))?;
            if header.node_count != segment.node_count {
                return Err(corrupt("segment node count mismatch"));
            }
            out.extend(header.directory_digest);
        }
        Ok(out)
    }

    /// The caller controls whether a legacy opaque segment payload is accepted.
    pub(crate) fn install(
        &self,
        db: &Database,
        segment: &UnifiedSegment,
        legacy_ok: bool,
    ) -> Result<()> {
        let v1 = !legacy_ok || segment.contents.starts_with(b"OSEG");
        if v1 {
            checked(segment)?;
        } else if content_id(segment.node_count, &segment.contents) != segment.id {
            return Err(corrupt("segment content address mismatch"));
        }
        let receipt = Self::receipt(segment, u8::from(v1))?;
        let path = self.path(segment.id);
        if let Some(prior) = self
            .receipts
            .get(segment.id.0)
            .map_err(|e| backend("read segment receipt", e))?
        {
            if prior.as_ref() != receipt.as_slice() {
                return Err(corrupt("existing segment receipt mismatch"));
            }
            return verify_existing_file(&path, segment);
        }
        let mut tmp = NamedTempFile::new_in(&self.dir).map_err(file_error)?;
        tmp.write_all(&segment.contents).map_err(file_error)?;
        tmp.as_file().sync_all().map_err(file_error)?;
        match tmp.persist_noclobber(&path) {
            Ok(file) => file.sync_all().map_err(file_error)?,
            Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
                verify_existing_file(&path, segment)?;
            }
            Err(err) => return Err(file_error(err.error)),
        }
        #[cfg(unix)]
        File::open(&self.dir)
            .and_then(|f| f.sync_all())
            .map_err(file_error)?;
        #[cfg(test)]
        crate::recovery_tests::crash_at("segment-renamed");
        let mut batch = db.batch().durability(Some(PersistMode::SyncAll));
        batch.insert(&self.receipts, segment.id.0.as_slice(), receipt);
        persist(batch)
    }

    /// Only touch verified OSEG metadata when the entire mapping fits the caller's allowance.
    pub(crate) fn warm(&self, id: SegmentId, limit: usize) -> Result<usize> {
        let Some(receipt) = self
            .receipts
            .get(id.0)
            .map_err(|e| backend("read segment receipt", e))?
        else {
            return Ok(0);
        };
        let (header, _) = receipt
            .split_first_chunk::<13>()
            .ok_or_else(|| corrupt("short segment receipt"))?;
        let size = u64::from_be_bytes(crate::record::fixed(&header[5..13])?);
        if header[0] != 1 || size > limit as u64 {
            return Ok(0);
        }
        self.open(id)?;
        Ok(size as usize)
    }

    pub(crate) fn open(&self, id: SegmentId) -> Result<UnifiedSegment> {
        let receipt = self
            .receipts
            .get(id.0)
            .map_err(|e| backend("read segment receipt", e))?;
        if let Some(receipt) = receipt {
            let (header, _) = receipt
                .split_first_chunk::<13>()
                .ok_or_else(|| corrupt("short segment receipt"))?;
            let count = u32::from_be_bytes(
                header[1..5]
                    .try_into()
                    .map_err(|_| corrupt("invalid segment count"))?,
            );
            let len = u64::from_be_bytes(
                header[5..13]
                    .try_into()
                    .map_err(|_| corrupt("invalid segment length"))?,
            );
            let contents = map_file(&self.path(id))?;
            if contents.len() as u64 != len {
                return Err(corrupt("segment file length differs from receipt"));
            }
            let segment = UnifiedSegment {
                id,
                node_count: count,
                contents,
            };
            match header[0] {
                0 if receipt.len() == 13 && content_id(count, &segment.contents) == id => {}
                1 if receipt.as_ref() == Self::receipt(&segment, 1)? => {}
                _ => return Err(corrupt("segment receipt mismatch")),
            }
            return Ok(segment);
        }
        let raw = self
            .legacy
            .get(id.0)
            .map_err(|e| backend("read legacy segment", e))?
            .ok_or_else(|| missing("segment", hex(id)))?;
        let count = *raw
            .first_chunk()
            .ok_or_else(|| corrupt("legacy segment length"))?;
        if blake3::hash(&raw).as_bytes() != &id.0 {
            return Err(corrupt("legacy segment checksum"));
        }
        Ok(UnifiedSegment {
            id,
            node_count: u32::from_be_bytes(count),
            contents: Bytes::from_owner(raw).slice(4..),
        })
    }
}

fn verify_existing_file(path: &Path, segment: &UnifiedSegment) -> Result<()> {
    let contents = map_file(path)?;
    if content_id(segment.node_count, &contents) != segment.id {
        return Err(corrupt("existing segment file has wrong address"));
    }
    Ok(())
}

fn map_file(path: &Path) -> Result<Bytes> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1); // FILE_SHARE_READ: existing mappings exclude writers/deleters.
    }
    let file = options.open(path).map_err(file_error)?;
    if file.metadata().map_err(file_error)?.len() == 0 {
        return Ok(Bytes::new());
    }
    mapped::contents(file).map_err(file_error)
}

#[allow(unsafe_code)]
mod mapped {
    use ontobase_traits::Bytes;
    use std::{fs::File, io};
    struct Mapping {
        map: memmap2::Mmap,
        _file: File,
    }
    impl AsRef<[u8]> for Mapping {
        fn as_ref(&self) -> &[u8] {
            &self.map
        }
    }
    pub(super) fn contents(file: File) -> io::Result<Bytes> {
        // SAFETY: Only immutable files in the database-owned segments directory reach this
        // boundary. Publication is create-once and never opens an existing inode for writing
        // or truncation. As with the WAL, the database directory must be exclusively managed
        // by the store. Bytes owns the read-only mapping until its last slice is released.
        let map = unsafe { memmap2::MmapOptions::new().map(&file)? };
        Ok(Bytes::from_owner(Mapping { map, _file: file }))
    }
}
