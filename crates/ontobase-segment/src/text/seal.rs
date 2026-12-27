//! Canonicalize the two nondeterministic details of a committed RamDirectory.
//! Only names and the small JSON manifests change. All Tantivy postings, stored
//! documents, fast fields and their checksums are copied verbatim.
use std::{cmp::Reverse, collections::BTreeMap, path::Path};

use ontobase_traits::LocalOrdinal;
use tantivy::{Directory, Index, directory::RamDirectory};

use super::{ExtensionBlock, Invalid, Result, bounded_u32, read_index};

// Tantivy 0.27 uses compact UUIDs in paths and hyphenated UUIDs in meta.json.
fn json_id(id: &str) -> String {
    format!(
        "\"{}-{}-{}-{}-{}\"",
        &id[..8],
        &id[8..12],
        &id[12..16],
        &id[16..20],
        &id[20..]
    )
}

pub(super) fn blocks(
    index: &Index,
    dir: &RamDirectory,
    tokenizer: &str,
    documents: &[(LocalOrdinal, &str)],
    lengths: &[u32],
) -> Result<Vec<ExtensionBlock>> {
    let searcher = read_index(index)?;
    let readers = searcher.segment_readers();
    let mut groups = Vec::with_capacity(readers.len());
    for reader in readers {
        let rows = reader.fast_fields().u64("source_row")?;
        groups.push((reader, rows));
    }
    // Tantivy writes descending max_doc. Break ties by source row: within a
    // tie, the JSON records differ only in segment_id (we have no deletes).
    groups.sort_by_key(|(reader, rows)| (Reverse(reader.max_doc()), rows.first(0)));

    let mut map = b"TM01".to_vec();
    map.extend(bounded_u32(groups.len())?.to_be_bytes());
    let mut names = BTreeMap::new();
    let original = dir.atomic_read(Path::new("meta.json"))?;
    let mut remaining = std::str::from_utf8(&original).map_err(|_| Invalid("Tantivy metadata"))?;
    let mut meta = String::with_capacity(original.len());
    for (slot, (reader, rows)) in readers.iter().zip(groups) {
        if slot.max_doc() != reader.max_doc() {
            return Err(Invalid("unexpected Tantivy segment ordering"));
        }
        let start = map.len();
        map.extend([0; 32]);
        map.extend(reader.max_doc().to_be_bytes());
        let mut hash = blake3::Hasher::new();
        hash.update(tokenizer.as_bytes());
        for doc in 0..reader.max_doc() {
            let row = rows
                .first(doc)
                .and_then(|v| usize::try_from(v).ok())
                .filter(|&row| row < documents.len())
                .ok_or(Invalid("Tantivy source row"))?;
            let (ordinal, text) = documents[row];
            map.extend(bounded_u32(row)?.to_be_bytes());
            map.extend(ordinal.0.to_be_bytes());
            map.extend(lengths[row].to_be_bytes());
            hash.update(&(text.len() as u64).to_be_bytes())
                .update(text.as_bytes());
        }
        hash.update(&map[start + 32..]);
        let mut id = *hash.finalize().as_bytes();
        // Preserve the version and variant bits of Tantivy's original UUIDs.
        id[6] = (id[6] & 0x0f) | 0x40;
        id[8] = (id[8] & 0x3f) | 0x80;
        let id = blake3::Hash::from_bytes(id).to_hex()[..32].to_owned();
        map[start..start + 32].copy_from_slice(id.as_bytes());
        let (head, tail) = remaining
            .split_once(&json_id(&slot.segment_id().uuid_string()))
            .ok_or(Invalid("missing Tantivy segment identifier"))?;
        meta.push_str(head);
        meta.push_str(&json_id(&id));
        remaining = tail;
        names.insert(reader.segment_id().uuid_string(), id);
    }
    meta.push_str(remaining);

    // A sorted set of restricted ASCII filenames is also a canonical JSON
    // array. The manifest itself is unmanaged and must not list itself.
    let mut paths = BTreeMap::new();
    for path in index.directory().list_managed_files() {
        let name = path.to_str().ok_or(Invalid("file name UTF-8"))?;
        if !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        {
            return Err(Invalid("invalid virtual file name"));
        }
        let canonical = if name == "meta.json" {
            name.to_owned()
        } else {
            let (id, suffix) = name.split_once('.').ok_or(Invalid("Tantivy file name"))?;
            let stable = names.get(id).ok_or(Invalid("unknown Tantivy file"))?;
            format!("{stable}.{suffix}")
        };
        if paths.insert(canonical, path).is_some() {
            return Err(Invalid("duplicate Tantivy file"));
        }
    }
    let managed = format!(
        "[\"{}\"]\n",
        paths
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\",\"")
    );
    paths.insert(".managed.json".into(), ".managed.json".into());
    let mut directory = b"TD01".to_vec();
    directory.extend(bounded_u32(paths.len())?.to_be_bytes());
    let mut data = Vec::new();
    for (name, path) in &paths {
        let start = data.len();
        match name.as_str() {
            "meta.json" => data.extend_from_slice(meta.as_bytes()),
            ".managed.json" => data.extend_from_slice(managed.as_bytes()),
            _ => data.extend_from_slice(&dir.open_read(path)?.read_bytes()?),
        }
        directory.extend(bounded_u32(name.len())?.to_be_bytes());
        directory.extend(name.as_bytes());
        directory.extend((start as u64).to_be_bytes());
        directory.extend(((data.len() - start) as u64).to_be_bytes());
    }
    Ok(vec![
        ExtensionBlock {
            kind: ExtensionBlock::TEXT_DIRECTORY,
            count: paths.len(),
            bytes: directory.into(),
        },
        ExtensionBlock {
            kind: ExtensionBlock::TEXT_FILES,
            count: data.len(),
            bytes: data.into(),
        },
        ExtensionBlock {
            kind: ExtensionBlock::TEXT_DOC_MAP,
            count: documents.len(),
            bytes: map.into(),
        },
    ])
}
