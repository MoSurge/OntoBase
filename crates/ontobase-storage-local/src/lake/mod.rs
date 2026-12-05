//! Immutable Iceberg and warm-file sets, selected by one source-epoch catalog CAS.
#![forbid(unsafe_code)]
mod avro;
mod bloom;
mod data;
mod iceberg;
mod projection;
mod reader;
#[cfg(test)]
mod tests;

use crate::{
    LocalStorage, Published, backend, corrupt, invalid, manifest, missing, persist,
    warm::shred::FieldRegistry,
};
use iceberg::{Files, PORTABLE, TABLES};
use ontobase_traits::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

type WireResult<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
fn wire(e: Box<dyn std::error::Error + Send + Sync>) -> Error {
    Error::Backend {
        operation: "Iceberg lake archive",
        source: e,
    }
}
fn parse(b: &[u8]) -> Result<Value> {
    serde_json::from_slice(b).map_err(|e| backend("decode lake record", e))
}
fn key(scope: &[u8], epoch: CommitEpoch, domain: &[u8; 32]) -> Vec<u8> {
    [scope, &epoch.0.to_be_bytes(), domain].concat()
}
pub(crate) fn lake_publication_root(record: &[u8]) -> Result<[u8; 32]> {
    let v = parse(record)?;
    let s = v["root"]
        .as_str()
        .ok_or_else(|| corrupt("missing lake root"))?;
    blake3::Hash::from_hex(s)
        .map(|h| *h.as_bytes())
        .map_err(|_| corrupt("invalid lake root"))
}
/// Bind this catalog key to the authenticated portable index, before a bundle can publish it.
pub(crate) fn verify_lake_domain(
    record: &[u8],
    key_suffix: &[u8],
    index: &[u8],
    tenant: TenantId,
) -> Result<()> {
    let r = parse(record)?;
    let archive = parse(index)?;
    let epoch = u64::from_be_bytes(
        key_suffix
            .get(..8)
            .and_then(|v| v.try_into().ok())
            .ok_or_else(|| corrupt("invalid lake epoch key"))?,
    );
    let domain: [u8; 32] = key_suffix
        .get(8..)
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| corrupt("invalid lake domain key"))?;
    let token = blake3::Hash::from_bytes(domain).to_hex();
    if r["source"] != epoch
        || archive["source"]["epoch"] != epoch
        || archive["source"]["tenant"] != tenant.0
        || r["schema"] != archive["source"]["schema"]
        || r["domain"] != token.as_str()
        || archive["authorization-domain"] != token.as_str()
    {
        return Err(corrupt("lake scope mismatch"));
    }
    for i in 0..3 {
        let last = archive["tables"][i]
            .as_array()
            .and_then(|history| history.last())
            .ok_or_else(|| corrupt("missing lake table generation"))?;
        let id = epoch
            .checked_mul(3)
            .and_then(|n| n.checked_add(i as u64 + 1))
            .ok_or_else(|| corrupt("snapshot ID out of range"))?;
        if last["id"] != id || r["snapshots"][i] != id {
            return Err(corrupt("lake generation mismatch"));
        }
    }
    Ok(())
}
fn snapshots(v: &Value) -> Result<LakeSnapshots> {
    let s = &v["snapshots"];
    let id = |i: usize| {
        s[i].as_u64()
            .ok_or_else(|| corrupt("missing lake snapshot ID"))
    };
    Ok(LakeSnapshots {
        objects: id(0)?,
        stated_facts: id(1)?,
        inferred_facts: id(2)?,
    })
}
pub(crate) fn matches_publication(record: &[u8], lake: &LakeSnapshots) -> Result<bool> {
    Ok(snapshots(&parse(record)?)? == *lake)
}
fn root(files: &Files) -> [u8; 32] {
    let mut hash = blake3::Hasher::new_derive_key("OntoBase/Iceberg/archive/1");
    for (name, bytes) in files {
        hash.update(&(name.len() as u64).to_be_bytes());
        hash.update(name.as_bytes());
        hash.update(&(bytes.len() as u64).to_be_bytes());
        hash.update(blake3::hash(bytes).as_bytes());
    }
    *hash.finalize().as_bytes()
}
fn uri(path: &Path) -> Result<String> {
    let name = path
        .to_str()
        .ok_or_else(|| invalid("lake path", "requires UTF-8"))?;
    let norm = name
        .strip_prefix(r"\\?\")
        .unwrap_or(name)
        .replace('\\', "/");
    let mut result = String::from("file://");
    if !norm.starts_with('/') {
        result.push('/');
    }
    for b in norm.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
            result.push(char::from(b))
        } else {
            use std::fmt::Write;
            write!(result, "%{b:02X}").map_err(|e| backend("write file URI", e))?;
        }
    }
    Ok(result)
}
fn safe(name: &str) -> bool {
    name.len() <= 256
        && name.split('/').all(|c| {
            !c.is_empty()
                && c != "."
                && c != ".."
                && c.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        })
}
fn put(dir: &Path, name: &str, b: &[u8]) -> WireResult<()> {
    if !safe(name) {
        return Err("invalid archive file name".into());
    }
    let path = dir.join(name);
    fs::create_dir_all(path.parent().ok_or("invalid file path")?)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(b)?;
    file.sync_all()?;
    Ok(())
}
fn sync_tree(path: &Path) -> WireResult<()> {
    #[cfg(unix)]
    {
        for e in fs::read_dir(path)? {
            let entry = e?;
            if entry.file_type()?.is_dir() {
                sync_tree(&entry.path())?;
            }
        }
        fs::File::open(path)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
fn validate(files: &Files) -> WireResult<Value> {
    let index: Value =
        serde_json::from_slice(files.get("archive.json").ok_or("missing lake directory")?)?;
    if index["format"] != 1 || index["tables"].as_array().is_none_or(|v| v.len() != 3) {
        return Err("invalid lake format".into());
    }
    FieldRegistry::restore(serde_json::from_value(index["registry"].clone())?)?;
    let derived = iceberg::render(&index, PORTABLE)?;
    let mut expected: BTreeSet<String> = derived.keys().cloned().collect();
    for (k, bytes) in &derived {
        if files.get(k) != Some(bytes) {
            return Err("broken Iceberg binding".into());
        }
    }
    expected.extend(["archive.json".into(), "aligned.sql".into()]);
    for (i, table) in TABLES.into_iter().enumerate() {
        let mut prev = 0;
        let mut first = 0i64;
        for (seq, g) in index["tables"][i]
            .as_array()
            .ok_or("missing table generations")?
            .iter()
            .enumerate()
        {
            let snap = g["id"].as_i64().ok_or("invalid snapshot ID")?;
            let rows = g["rows"].as_i64().ok_or("row count")?;
            if rows < 0 || snap <= prev || g["first"] != first {
                return Err("invalid snapshot or row lineage".into());
            }
            first = first.checked_add(rows).ok_or("row count overflow")?;
            prev = snap;
            let data = format!("{table}/data/{snap}.parquet");
            let stat = format!("{table}/metadata/{snap}.puffin");
            let b = files.get(&data).ok_or("missing Parquet file")?;
            if g["data_digest"] != blake3::hash(b).to_hex().as_str()
                || g["size"] != b.len()
                || !b.starts_with(b"PAR1")
                || !b.ends_with(b"PAR1")
            {
                return Err("bad data file".into());
            }
            data::verify_rows(b.clone(), &g["schema"], rows, i == 0)?;
            let b = files.get(&stat).ok_or("missing Puffin file")?;
            let footer = g["footer"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or("Puffin footer size")?;
            if g["stat_digest"] != blake3::hash(b).to_hex().as_str()
                || footer < 16
                || footer > b.len()
                || b.len() < 20
                || g["stat_size"] != b.len()
                || !b.starts_with(b"PFA1")
                || !b.ends_with(b"PFA1")
                || &b[b.len() - footer..][..4] != b"PFA1"
                || &b[b.len() - 12..b.len() - 8] != (footer as u32 - 16).to_le_bytes().as_slice()
                || b[b.len() - 8..b.len() - 4] != [0; 4]
            {
                return Err("Puffin container integrity".into());
            }
            let json: Value = serde_json::from_slice(&b[b.len() - footer + 4..b.len() - 12])?;
            let blobs = json["blobs"].as_array().ok_or("missing Puffin blobs")?;
            if g["blobs"].as_array().is_none_or(|m| m.len() != blobs.len()) {
                return Err("Puffin directory mismatch".into());
            }
            for (n, blob) in blobs.iter().enumerate() {
                let mut descriptor = blob.clone();
                let o = descriptor.as_object_mut().ok_or("Puffin descriptor")?;
                let off = o
                    .remove("offset")
                    .and_then(|v| v.as_u64())
                    .ok_or("blob offset")?;
                let len = o
                    .remove("length")
                    .and_then(|v| v.as_u64())
                    .ok_or("blob length")?;
                if off < 4
                    || off
                        .checked_add(len)
                        .is_none_or(|e| e > (b.len() - footer) as u64)
                    || descriptor != g["blobs"][n]
                    || descriptor["type"] != bloom::TYPE
                    || descriptor["snapshot-id"] != snap
                    || descriptor["sequence-number"] != seq + 1
                    || descriptor["properties"]["table-uuid"] != g["uuid"]
                    || descriptor["properties"]["domain"] != index["authorization-domain"]
                {
                    return Err("Puffin blob scope mismatch".into());
                }
            }
            expected.extend([data, stat]);
        }
    }
    for name in index["warm-files"]
        .as_array()
        .ok_or("missing warm directory")?
    {
        let name = name.as_str().ok_or("invalid warm name")?;
        if !name.starts_with("warm/")
            || !safe(name)
            || !name.ends_with(".vortex")
            || !files.contains_key(name)
        {
            return Err("missing warm block".into());
        }
        expected.insert(name.into());
    }
    if files.keys().any(|n| !safe(n) || !expected.contains(n)) || files.len() != expected.len() {
        return Err("incomplete archive closure".into());
    }
    Ok(index)
}

impl LocalStorage {
    pub(crate) fn archive_binding(&self, scope: &[u8; 10], ids: &LakeSnapshots) -> Result<bool> {
        let Some(base) = ids.objects.checked_sub(1) else {
            return Ok(false);
        };
        if base % 3 != 0
            || ids.stated_facts.checked_sub(1) != Some(ids.objects)
            || ids.inferred_facts.checked_sub(1) != Some(ids.stated_facts)
        {
            return Ok(false);
        }
        let prefix = [scope.as_slice(), &(base / 3).to_be_bytes()].concat();
        let Some(row) = self.lake_publications.prefix(&prefix).next() else {
            return Ok(false);
        };
        let (_, record) = row
            .into_inner()
            .map_err(|e| backend("verify source archive receipt", e))?;
        matches_publication(&record, ids)
    }
    /// Optional pruning for a field of an already scoped receipt. Absence of a usable
    /// hint requests an exact scan of the authorized table. A declared archive must
    /// still pass complete verification before it is exposed as a trusted artifact.
    pub fn lake_might_match(
        &self,
        publication: &LakePublication,
        table: &str,
        field: i32,
        overflow_predicate: Option<u32>,
        value: &crate::warm::shred::WarmValue,
    ) -> Result<bool> {
        let i = TABLES
            .iter()
            .position(|t| *t == table)
            .ok_or_else(|| invalid("lake table", "unknown table"))?;
        let id = [
            publication.snapshots.objects,
            publication.snapshots.stated_facts,
            publication.snapshots.inferred_facts,
        ][i];
        let dir = self
            .lake_dir
            .join(blake3::Hash::from_bytes(publication.root).to_hex().as_str());
        // The portable file directory is authenticated by the catalog's BLAKE3 root.
        // A candidate native optimization sidecar can be independently unavailable.
        let canonical = self.verified_portable(&dir, &publication.root)?;
        let index = parse(
            canonical
                .get("archive.json")
                .ok_or_else(|| corrupt("missing archive index"))?,
        )?;
        let g = index["tables"][i]
            .as_array()
            .and_then(|history| history.iter().find(|g| g["id"] == id))
            .ok_or_else(|| corrupt("unbound lake snapshot"))?;
        let hash = blake3::Hash::from_hex(
            g["stat_digest"]
                .as_str()
                .ok_or_else(|| corrupt("missing Puffin digest"))?,
        )
        .map_err(|_| corrupt("bad Puffin digest"))?;
        let (m, b) = data::variant(value).map_err(wire)?;
        let mut key = (m.len() as u64).to_be_bytes().to_vec();
        key.extend(m);
        key.extend(b);
        let Ok(side) = fs::read(
            dir.join("standard")
                .join(table)
                .join("metadata")
                .join(format!("{id}.puffin")),
        ) else {
            return Ok(true);
        };
        Ok(bloom::hint(&side, hash, id, field, overflow_predicate, &key).unwrap_or(true))
    }
    /// Trusted filesystem boundary for an already-authorized publication.
    pub fn lake_directory(&self, publication: &LakePublication) -> Result<PathBuf> {
        self.lake_files(&publication.root)?;
        Ok(self
            .lake_dir
            .join(blake3::Hash::from_bytes(publication.root).to_hex().as_str())
            .join("standard"))
    }
    pub(crate) fn lake_files(&self, root_id: &[u8; 32]) -> Result<Vec<(String, Bytes)>> {
        let dir = self
            .lake_dir
            .join(blake3::Hash::from_bytes(*root_id).to_hex().as_str());
        let files = self.verified_portable(&dir, root_id)?;
        let index = validate(&files).map_err(wire)?;
        let standard = dir.join("standard");
        let native = iceberg::render(
            &index,
            &uri(&standard
                .canonicalize()
                .map_err(|e| backend("pin lake directory", e))?)?,
        )
        .map_err(wire)?;
        for (name, bytes) in &files {
            let expected = native.get(name).unwrap_or(bytes);
            let real = fs::read(standard.join(name))
                .map_err(|e| backend("verify published lake file", e))?;
            if expected.as_ref() != real.as_slice() {
                return Err(corrupt("published lake file digest mismatch"));
            }
        }
        Ok(files.into_iter().collect())
    }
    fn verified_portable(&self, dir: &Path, root_id: &[u8; 32]) -> Result<Files> {
        let entries: Vec<String> = serde_json::from_slice(
            &fs::read(dir.join("directory.json")).map_err(|e| backend("read lake directory", e))?,
        )
        .map_err(|e| backend("decode lake directory", e))?;
        let mut files = Files::new();
        for name in entries {
            if !safe(&name) || files.contains_key(&name) {
                return Err(corrupt("invalid archive directory"));
            }
            let b = fs::read(dir.join("files").join(&name))
                .map_err(|e| backend("read frozen lake file", e))?;
            files.insert(name, b.into());
        }
        if root(&files) != *root_id {
            return Err(corrupt("lake content address mismatch"));
        }
        Ok(files)
    }
    pub(crate) fn install_lake_files(
        &self,
        expected: &[u8; 32],
        input: &[(String, Bytes)],
    ) -> Result<()> {
        let files: Files = input.iter().cloned().collect();
        if files.len() != input.len() || root(&files) != *expected {
            return Err(corrupt("invalid lake content directory"));
        }
        let index = validate(&files).map_err(wire)?;
        let install = || -> WireResult<()> {
            fs::create_dir_all(&self.lake_dir)?;
            let parent = fs::canonicalize(&self.lake_dir)?;
            let target = parent.join(blake3::Hash::from_bytes(*expected).to_hex().as_str());
            if target.exists() {
                self.lake_files(expected)?;
                return Ok(());
            }
            let staging = tempfile::tempdir_in(&parent)?;
            let native = iceberg::render(&index, &uri(&target.join("standard"))?)?;
            for (name, b) in &files {
                put(&staging.path().join("files"), name, b)?;
                #[cfg(test)]
                if name.starts_with("facts_stated/data/") {
                    tests::interrupt("between-tables");
                }
                put(
                    &staging.path().join("standard"),
                    name,
                    native.get(name).unwrap_or(b),
                )?;
            }
            put(
                staging.path(),
                "directory.json",
                &serde_json::to_vec(&files.keys().collect::<Vec<_>>())?,
            )?;
            sync_tree(staging.path())?;
            match fs::rename(staging.path(), &target) {
                Ok(()) => {}
                Err(_) if target.exists() => {
                    self.lake_files(expected)?;
                }
                Err(e) => return Err(e.into()),
            }
            #[cfg(unix)]
            fs::File::open(parent)?.sync_all()?;
            Ok(())
        };
        install().map_err(wire)
    }
    pub(crate) fn inspect_projection(
        &self,
        source: &BranchVersion,
        domain: [u8; 32],
    ) -> Result<LakePublication> {
        let state = self.pinned_version(source)?;
        let branch = self.active_branch(&source.branch)?;
        if branch.version()?.generation != source.generation {
            return Err(Error::Fenced);
        }
        let record = self
            .lake_publications
            .get(key(&branch.scope, source.head, &domain))
            .map_err(|e| backend("read lake publication", e))?
            .ok_or_else(|| missing("lake publication", "authorized snapshot"))?;
        let ids = snapshots(&parse(&record)?)?;
        if state.lake.as_ref() != Some(&ids) {
            return Err(corrupt("unbound lake snapshot"));
        }
        let root = lake_publication_root(&record)?;
        let files = self.lake_files(&root)?;
        let index = files
            .iter()
            .find(|(name, _)| name == "archive.json")
            .ok_or_else(|| corrupt("missing scoped lake index"))?;
        verify_lake_domain(
            &record,
            &key(&[], source.head, &domain),
            &index.1,
            source.branch.tenant,
        )?;
        Ok(LakePublication {
            source: source.clone(),
            snapshots: ids,
            root,
        })
    }
    pub(crate) fn publish_projection(&self, p: LakeProjection) -> Result<LakePublication> {
        let branch = self.active_branch(&p.source.branch)?;
        if branch.version()? != p.source {
            return Err(Error::Fenced);
        }
        let scope = &branch.scope;
        let k = key(scope, p.source.head, &p.domain);
        if self
            .lake_publications
            .contains_key(&k)
            .map_err(|e| backend("check lake retry", e))?
        {
            return self.inspect_projection(&p.source, p.domain);
        }
        let mut files = Files::new();
        for row in self.lake_publications.prefix(scope).rev() {
            let (old, record) = row
                .into_inner()
                .map_err(|e| backend("read lake predecessor", e))?;
            if old.len() != 50 {
                return Err(corrupt("malformed lake publication key"));
            }
            if old[18..] == p.domain && old[10..18] < k[10..18] {
                files = self
                    .lake_files(&lake_publication_root(&record)?)?
                    .into_iter()
                    .collect();
                break;
            }
        }
        if self
            .read_entailed_checkpoint(&p.source.branch, Some(p.source.head))?
            .is_none_or(|cp| {
                cp.epoch != p.source.head || cp.schema != p.source.schema || cp.rules != p.rules
            })
        {
            return Err(Error::NotEntailed {
                requested: p.source.head,
                available: None,
            });
        }
        p.control.check()?;
        let ids = iceberg::extend(&mut files, &p).map_err(wire)?;
        let bytes = files
            .values()
            .try_fold(0usize, |n, v| n.checked_add(v.len()))
            .ok_or_else(|| invalid("lake size", "overflow"))?;
        if bytes > p.max_bytes {
            return Err(Error::ReasoningBudget {
                epoch: p.source.head,
                stratum: None,
                rule: None,
                resource: "lake bytes",
                used: bytes,
                limit: p.max_bytes,
            });
        }
        let root_id = root(&files);
        self.install_lake_files(&root_id, &files.into_iter().collect::<Vec<_>>())?;
        let _guard = self.writer()?;
        if branch.version()? != p.source {
            return Err(Error::Fenced);
        }
        if self
            .lake_publications
            .contains_key(&k)
            .map_err(|e| backend("lake publication CAS", e))?
        {
            return self.inspect_projection(&p.source, p.domain);
        }
        let head = branch.published.load_full();
        let mut state = head.state.clone();
        let lake = LakeSnapshots {
            objects: ids[0],
            stated_facts: ids[1],
            inferred_facts: ids[2],
        };
        state.lake = Some(lake.clone());
        let mut batch = self.batch();
        let record = json!({"root":blake3::Hash::from_bytes(root_id).to_hex().as_str(),"snapshots":ids,"domain":blake3::Hash::from_bytes(p.domain).to_hex().as_str(),"source":p.source.head.0,"schema":p.source.schema.0});
        batch.insert(
            &self.lake_publications,
            k,
            serde_json::to_vec(&record).map_err(|e| backend("encode lake receipt", e))?,
        );
        batch.insert(
            &self.history,
            manifest::history_key(scope, state.commit),
            manifest::encode(&state)?,
        );
        #[cfg(test)]
        tests::interrupt("before-cas");
        p.control.check()?;
        persist(batch)?;
        #[cfg(test)]
        tests::interrupt("after-cas");
        branch.published.store(Arc::new(Published {
            state,
            overlay: head.overlay.clone(),
        }));
        Ok(LakePublication {
            source: p.source,
            snapshots: lake,
            root: root_id,
        })
    }
}
