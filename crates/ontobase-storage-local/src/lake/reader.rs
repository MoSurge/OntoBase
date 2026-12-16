//! Pin an authenticated file set once. Chunks borrow immutable byte owners.
use super::*;
use ontobase_segment::lake::{LakeArchiveIndex, LakeArchiveProvider};
use std::collections::BTreeMap;

struct Side {
    id: u64,
    digest: [u8; 32],
}
struct Reader {
    publication: LakePublication,
    directory: Vec<LakeFile>,
    data: BTreeMap<[u8; 32], Bytes>,
    max_chunk: u32,
    sides: BTreeMap<&'static str, Side>,
}
#[async_trait]
impl LakeReader for Reader {
    fn publication(&self) -> &LakePublication {
        &self.publication
    }
    fn files(&self) -> &[LakeFile] {
        &self.directory
    }
    async fn read(&self, id: [u8; 32], offset: u64, length: u32) -> Result<Bytes> {
        let bytes = self.data.get(&id).ok_or(Error::PermissionDenied)?;
        let end = offset
            .checked_add(u64::from(length))
            .filter(|end| *end <= bytes.len() as u64 && length > 0 && length <= self.max_chunk)
            .ok_or_else(|| invalid("lake chunk", "range exceeds file or budget"))?;
        Ok(bytes.slice(offset as usize..end as usize))
    }
}

impl LakeArchiveIndex for Reader {
    type Value = crate::warm::shred::WarmValue;

    fn might_match(
        &self,
        table: &str,
        field: i32,
        overflow_predicate: Option<u32>,
        value: &Self::Value,
    ) -> Result<bool> {
        let side = self
            .sides
            .get(table)
            .ok_or_else(|| invalid("lake table", "unknown table"))?;
        let Some(bytes) = self.data.get(&side.digest) else {
            return Ok(true);
        };
        // SQL nulls are not indexed. Composite equality, numeric zero/NaN
        // normalization and very large keys need exact evaluation. Never
        // descend into a caller-provided collection in a pruning hint.
        use crate::warm::shred::WarmValue as V;
        match value {
            V::Null | V::Object(_) | V::List(_) => return Ok(true),
            V::F64(n) if !f64::from_bits(*n).is_normal() => return Ok(true),
            V::Binary(v) if v.len() > 1 << 20 => return Ok(true),
            V::Utf8(v) if v.len() > 1 << 20 => return Ok(true),
            _ => {}
        }
        let (metadata, encoded) = data::variant(value).map_err(wire)?;
        let mut key = (metadata.len() as u64).to_be_bytes().to_vec();
        key.extend(metadata);
        key.extend(encoded);
        Ok(bloom::hint(
            bytes,
            blake3::Hash::from_bytes(side.digest),
            side.id,
            field,
            overflow_predicate,
            &key,
        )
        .unwrap_or(true))
    }
}

#[async_trait]
impl LakeArchiveProvider for LocalStorage {
    type Value = crate::warm::shred::WarmValue;

    async fn verified_archive(
        &self,
        source: &BranchVersion,
        domain: [u8; 32],
        limits: BundleLimits,
    ) -> Result<Arc<dyn LakeArchiveIndex<Value = Self::Value>>> {
        Ok(Arc::new(self.verified_reader(
            source,
            domain,
            LakeLayout::Portable,
            limits,
        )?))
    }
}

fn bounded_read(path: &Path, expected: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let file = fs::File::open(path).map_err(|e| backend("open pinned lake file", e))?;
    let mut contents = Vec::new();
    contents
        .try_reserve_exact(usize::try_from(expected).map_err(|_| invalid("lake size", "overflow"))?)
        .map_err(|_| invalid("lake size", "reservation failed"))?;
    // A file replaced after stat may not consume more than its reservation.
    let mut input = file.take(expected);
    std::io::copy(&mut input, &mut contents).map_err(|e| backend("pin lake file", e))?;
    let mut extra = [0];
    if contents.len() as u64 != expected
        || input
            .into_inner()
            .read(&mut extra)
            .map_err(|e| backend("check lake file", e))?
            != 0
    {
        return Err(corrupt("file changed during lake pin"));
    }
    Ok(contents)
}

impl LocalStorage {
    pub(crate) fn pin_lake_files(
        &self,
        source: &BranchVersion,
        domain: [u8; 32],
        layout: LakeLayout,
        limits: BundleLimits,
    ) -> Result<Arc<dyn LakeReader>> {
        Ok(Arc::new(
            self.verified_reader(source, domain, layout, limits)?,
        ))
    }
    fn verified_reader(
        &self,
        source: &BranchVersion,
        domain: [u8; 32],
        layout: LakeLayout,
        limits: BundleLimits,
    ) -> Result<Reader> {
        let state = self.pinned_version(source)?;
        let branch = self.active_branch(&source.branch)?;
        if branch.version()?.generation != source.generation {
            return Err(Error::Fenced);
        }
        let raw = self
            .lake_publications
            .get(key(&branch.scope, source.head, &domain))
            .map_err(|e| backend("read lake publication", e))?
            .ok_or_else(|| missing("lake publication", "authorized snapshot"))?;
        let id = lake_publication_root(&raw)?;
        let snaps = snapshots(&parse(&raw)?)?;
        if state.lake.as_ref() != Some(&snaps) {
            return Err(corrupt("unbound lake file set"));
        }
        let dir = self
            .lake_dir
            .join(blake3::Hash::from_bytes(id).to_hex().as_str());
        let size_error = || invalid("lake directory", "exceeds file or byte budget");
        let paths_size = fs::metadata(dir.join("directory.json"))
            .map_err(|e| backend("read lake inventory size", e))?
            .len();
        if limits.max_chunk_bytes == 0
            || paths_size
                > limits
                    .max_bytes
                    .min((limits.max_objects.saturating_mul(260)) as u64)
        {
            return Err(size_error());
        }
        let encoded_names = bounded_read(&dir.join("directory.json"), paths_size)?;
        // A valid inventory is a flat list of safe ASCII names, each with two
        // quotes. Refuse dense lists of tiny/empty strings before serde_json
        // can allocate a vector far larger than the reserved object count.
        if encoded_names.iter().filter(|&&b| b == b'"').count()
            > limits.max_objects.saturating_mul(2)
        {
            return Err(size_error());
        }
        let names: Vec<String> = serde_json::from_slice(&encoded_names)
            .map_err(|e| backend("read lake inventory", e))?;
        drop(encoded_names);
        if names.len() > limits.max_objects {
            return Err(size_error());
        }
        let mut total = 0u64;
        let mut files = Files::new();
        for name in names {
            if !safe(&name) || files.contains_key(&name) {
                return Err(corrupt("invalid lake inventory entry"));
            }
            let path = dir.join("files").join(&name);
            let len = fs::metadata(&path)
                .map_err(|e| backend("size pinned lake file", e))?
                .len();
            total = total
                .checked_add(len)
                .filter(|v| *v <= limits.max_bytes)
                .ok_or_else(size_error)?;
            let bytes = bounded_read(&path, len)?;
            files.insert(name, bytes.into());
        }
        if root(&files) != id {
            return Err(corrupt("lake directory content address mismatch"));
        }
        let index = validate(&files).map_err(wire)?;
        if index["source"]["schema"] != source.schema.0 {
            return Err(corrupt("lake schema mismatch"));
        }
        verify_lake_domain(
            &raw,
            &key(&[], source.head, &domain),
            files
                .get("archive.json")
                .ok_or_else(|| corrupt("missing archive index"))?,
            source.branch.tenant,
        )?;
        let mut sides = BTreeMap::new();
        for (table, id) in
            TABLES
                .into_iter()
                .zip([snaps.objects, snaps.stated_facts, snaps.inferred_facts])
        {
            // validate() has bound every digest, UUID, field and sequence to
            // the authenticated index. Select only this generation's blobs.
            let bytes = files
                .get(&format!("{table}/metadata/{id}.puffin"))
                .ok_or_else(|| corrupt("missing bound lake statistics"))?;
            sides.insert(
                table,
                Side {
                    id,
                    digest: *blake3::hash(bytes).as_bytes(),
                },
            );
        }
        if let LakeLayout::LocalFileUri(prefix) = layout {
            if !prefix.starts_with("file:///")
                || prefix.len() > 8192
                || prefix.bytes().any(|b| b.is_ascii_control())
            {
                return Err(invalid("lake URI", "invalid local file URI"));
            }
            files.extend(iceberg::render(&index, &prefix).map_err(wire)?);
        }
        let mut sum = 0u64;
        let mut directory = Vec::new();
        let mut data = BTreeMap::new();
        for (name, bytes) in files {
            let length = bytes.len() as u64;
            sum = sum
                .checked_add(length)
                .filter(|n| *n <= limits.max_bytes)
                .ok_or_else(size_error)?;
            let digest = *blake3::hash(&bytes).as_bytes();
            directory.push(LakeFile {
                name,
                digest,
                length,
            });
            data.entry(digest).or_insert(bytes);
        }
        Ok(Reader {
            publication: LakePublication {
                source: source.clone(),
                snapshots: snaps,
                root: id,
            },
            directory,
            data,
            max_chunk: limits.max_chunk_bytes,
            sides,
        })
    }
}
