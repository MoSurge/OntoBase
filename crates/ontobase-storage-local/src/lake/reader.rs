//! Pin an authenticated file set once. Chunks borrow immutable byte owners.
use super::*;
use std::collections::BTreeMap;

struct Reader {
    publication: LakePublication,
    directory: Vec<LakeFile>,
    data: BTreeMap<[u8; 32], Bytes>,
    max_chunk: u32,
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

impl LocalStorage {
    pub(crate) fn pin_lake_files(
        &self,
        source: &BranchVersion,
        domain: [u8; 32],
        layout: LakeLayout,
        limits: BundleLimits,
    ) -> Result<Arc<dyn LakeReader>> {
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
        let names: Vec<String> = serde_json::from_slice(
            &fs::read(dir.join("directory.json")).map_err(|e| backend("read lake inventory", e))?,
        )
        .map_err(|e| backend("read lake inventory", e))?;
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
            let bytes = fs::read(path).map_err(|e| backend("pin lake file", e))?;
            if len != bytes.len() as u64 {
                return Err(corrupt("file changed during lake pin"));
            }
            files.insert(name, bytes.into());
        }
        if root(&files) != id {
            return Err(corrupt("lake directory content address mismatch"));
        }
        let index = validate(&files).map_err(wire)?;
        verify_lake_domain(
            &raw,
            &key(&[], source.head, &domain),
            files
                .get("archive.json")
                .ok_or_else(|| corrupt("missing archive index"))?,
            source.branch.tenant,
        )?;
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
        Ok(Arc::new(Reader {
            publication: LakePublication {
                source: source.clone(),
                snapshots: snaps,
                root: id,
            },
            directory,
            data,
            max_chunk: limits.max_chunk_bytes,
        }))
    }
}
