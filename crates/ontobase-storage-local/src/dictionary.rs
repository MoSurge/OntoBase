//! Branch-local immutable dictionary rows and their WAL-backed codec manifest.
use std::collections::HashMap;
use std::sync::Arc;

use crossbeam_skiplist::SkipMap;
use fjall::{Database, Keyspace, PersistMode};
use ontobase_id::dictionary::{
    DictionaryError, DictionaryRow, FSST_VERSION, RAW_VERSION, SymbolTable, TRAINING_BYTES,
    TRAINING_ROWS, fingerprint, first_id, ready_to_train,
};
use ontobase_traits::{Error, Result};

use crate::{backend, corrupt};

const MANIFEST: u8 = b'M';
const ROW: u8 = b'R';
const MAGIC: &[u8; 4] = b"OBD1";
const HEADER: usize = 4 + 1 + 4 + 8;
const CHECKSUM: usize = 32;
const MAX_ROW_BYTES: usize = u32::MAX as usize;

pub(crate) struct DictionaryStore {
    space: Keyspace,
    /// Readers consult only the scope index. V1 never changes once published.
    active: SkipMap<Box<[u8]>, Arc<SymbolTable>>,
    /// Forks with identical symbols share a compressor, even after a cold start.
    tables: SkipMap<[u8; 32], Arc<SymbolTable>>,
}

#[derive(Default)]
struct Manifest {
    raw_count: u32,
    raw_bytes: u64,
    table: Option<Arc<SymbolTable>>,
}

impl Manifest {
    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(MAGIC);
        bytes.push(if self.table.is_some() {
            FSST_VERSION
        } else {
            RAW_VERSION
        });
        bytes.extend_from_slice(&self.raw_count.to_be_bytes());
        bytes.extend_from_slice(&self.raw_bytes.to_be_bytes());
        if let Some(table) = &self.table {
            bytes.extend_from_slice(&table.to_bytes());
        }
        let checksum = blake3::hash(&bytes);
        bytes.extend_from_slice(checksum.as_bytes());
        bytes
    }
}

fn key(prefix: &[u8], tag: u8) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(prefix.len() + 9);
    bytes.extend_from_slice(prefix);
    bytes.push(tag);
    bytes
}

fn row_key(prefix: &[u8], id: u64) -> Vec<u8> {
    let mut bytes = key(prefix, ROW);
    bytes.extend_from_slice(&id.to_be_bytes());
    bytes
}

fn io(err: fjall::Error) -> Error {
    backend("dictionary I/O", err)
}
fn codec(err: DictionaryError) -> Error {
    match err {
        DictionaryError::RowTooLong { .. } => crate::invalid("dictionary text", err.to_string()),
        _ => backend("dictionary codec", err),
    }
}

impl DictionaryStore {
    pub(crate) fn new(space: Keyspace) -> Self {
        Self {
            space,
            active: SkipMap::new(),
            tables: SkipMap::new(),
        }
    }

    pub(crate) fn space(&self) -> &Keyspace {
        &self.space
    }

    pub(crate) fn validate(&self, prefix: &[u8]) -> Result<()> {
        self.load_manifest(prefix).map(|_| ())
    }

    fn cached_table(&self, prefix: &[u8]) -> Option<Arc<SymbolTable>> {
        self.active.get(prefix).map(|entry| entry.value().clone())
    }

    fn active_table(&self, prefix: &[u8]) -> Result<Option<Arc<SymbolTable>>> {
        match self.cached_table(prefix) {
            Some(table) => Ok(Some(table)),
            None => Ok(self.load_manifest(prefix)?.table),
        }
    }

    /// Publish a newly trained table only after its manifest is durable.
    pub(crate) fn cache_table(&self, prefix: &[u8], table: &Arc<SymbolTable>) {
        let digest = *blake3::hash(&table.to_bytes()).as_bytes();
        let shared = self.tables.get_or_insert(digest, table.clone());
        self.active
            .get_or_insert(prefix.into(), shared.value().clone());
    }

    fn load_manifest(&self, prefix: &[u8]) -> Result<Manifest> {
        let Some(bytes) = self.space.get(key(prefix, MANIFEST)).map_err(io)? else {
            if self
                .space
                .prefix(key(prefix, ROW))
                .next()
                .map(fjall::Guard::key)
                .transpose()
                .map_err(io)?
                .is_some()
            {
                return Err(corrupt("dictionary rows have no manifest"));
            }
            return Ok(Manifest::default());
        };
        if bytes.len() < HEADER + CHECKSUM {
            return Err(corrupt("truncated dictionary manifest"));
        }
        let (body, checksum) = bytes.split_at(bytes.len() - CHECKSUM);
        if &body[..4] != MAGIC || blake3::hash(body).as_bytes() != checksum {
            return Err(corrupt("dictionary manifest header or checksum mismatch"));
        }
        let raw_count = u32::from_be_bytes(
            body[5..9]
                .try_into()
                .map_err(|_| corrupt("invalid raw row count"))?,
        );
        let raw_bytes = u64::from_be_bytes(
            body[9..17]
                .try_into()
                .map_err(|_| corrupt("invalid raw byte count"))?,
        );
        let table = match body[4] {
            RAW_VERSION if body.len() == HEADER => None,
            FSST_VERSION => {
                let table_bytes = &body[HEADER..];
                let digest = *blake3::hash(table_bytes).as_bytes();
                let shared = if let Some(entry) = self.tables.get(&digest) {
                    entry
                } else {
                    let table = Arc::new(SymbolTable::from_bytes(table_bytes).map_err(codec)?);
                    self.tables.get_or_insert(digest, table)
                };
                let table = shared.value().clone();
                self.active.get_or_insert(prefix.into(), table.clone());
                Some(table)
            }
            _ => {
                return Err(corrupt(
                    "unknown dictionary table version or invalid raw manifest",
                ));
            }
        };
        Ok(Manifest {
            raw_count,
            raw_bytes,
            table,
        })
    }

    pub(crate) fn contains(&self, prefix: &[u8], id: u64) -> Result<bool> {
        self.space.contains_key(row_key(prefix, id)).map_err(io)
    }

    pub(crate) fn resolve_bounded(
        &self,
        prefix: &[u8],
        id: u64,
        epoch: ontobase_traits::CommitEpoch,
        limit: usize,
    ) -> Result<String> {
        let length = self
            .space
            .size_of(row_key(prefix, id))
            .map_err(io)?
            .ok_or_else(|| Error::NotFound {
                kind: "dictionary row",
                key: id.to_string(),
            })? as usize;
        // One stored byte expands to at most eight FSST bytes. Also reserve the input
        // and space for the caller's owned, canonical result while it copies the text.
        let needed = length.saturating_mul(17);
        if needed > limit {
            return Err(Error::ReasoningBudget {
                epoch,
                stratum: None,
                rule: None,
                resource: "dictionary bytes",
                used: needed,
                limit,
            });
        }
        self.resolve(prefix, id)
    }
    pub(crate) fn resolve(&self, prefix: &[u8], id: u64) -> Result<String> {
        let bytes = self
            .space
            .get(row_key(prefix, id))
            .map_err(io)?
            .ok_or_else(|| Error::NotFound {
                kind: "dictionary row",
                key: id.to_string(),
            })?;
        let row = DictionaryRow::parse(&bytes).map_err(codec)?;
        let table = if row.version() == FSST_VERSION {
            self.active_table(prefix)?
        } else {
            None
        };
        Ok(row
            .verified_text(table.as_deref())
            .map_err(codec)?
            .into_owned())
    }

    pub(crate) fn intern(&self, db: &Database, prefix: &[u8], text: &str) -> Result<u64> {
        Ok(self.intern_many(db, prefix, &[text])?[0])
    }

    pub(crate) fn lookup(&self, prefix: &[u8], text: &str) -> Result<Option<u64>> {
        let (id, occupied) = self.probe(prefix, text, fingerprint(text), None, &HashMap::new())?;
        Ok(occupied.then_some(id))
    }

    /// Called under the same writer lock as branch cloning and fact commits.
    pub(crate) fn intern_many(
        &self,
        db: &Database,
        prefix: &[u8],
        texts: &[&str],
    ) -> Result<Vec<u64>> {
        let mut batch = db.batch().durability(Some(PersistMode::SyncAll));
        let (ids, promoted) = self.stage_many(&mut batch, prefix, texts)?;
        if !batch.is_empty() {
            batch.commit().map_err(io)?;
            if let Some(table) = promoted {
                self.cache_table(prefix, &table);
            }
        }
        Ok(ids)
    }

    pub(crate) fn stage_many(
        &self,
        batch: &mut fjall::OwnedWriteBatch,
        prefix: &[u8],
        texts: &[&str],
    ) -> Result<(Vec<u64>, Option<Arc<SymbolTable>>)> {
        if texts.is_empty() {
            return Ok((Vec::new(), None));
        }
        let mut state = match self.cached_table(prefix) {
            // V1 rows never update the durable V0 sampling counters.
            Some(table) => Manifest {
                table: Some(table),
                ..Manifest::default()
            },
            None => self.load_manifest(prefix)?,
        };
        let mut seen = HashMap::new();
        let mut raw_samples = Vec::new();
        let mut ids = Vec::with_capacity(texts.len());
        for &text in texts {
            DictionaryRow::check_size(text.len(), MAX_ROW_BYTES).map_err(codec)?;
            let digest = fingerprint(text);
            let (id, occupied) = self.probe(prefix, text, digest, state.table.as_deref(), &seen)?;
            if !occupied {
                let row =
                    DictionaryRow::encode(text, digest, state.table.as_deref(), MAX_ROW_BYTES)
                        .map_err(codec)?;
                batch.insert(&self.space, row_key(prefix, id), row);
                if state.table.is_none() {
                    state.raw_count = state
                        .raw_count
                        .checked_add(1)
                        .ok_or_else(|| corrupt("raw row count overflow"))?;
                    state.raw_bytes = state
                        .raw_bytes
                        .checked_add(text.len() as u64)
                        .ok_or_else(|| corrupt("raw byte count overflow"))?;
                    raw_samples.push(&text.as_bytes()[..text.len().min(TRAINING_BYTES)]);
                    if ready_to_train(
                        state.raw_count as usize,
                        usize::try_from(state.raw_bytes).unwrap_or(usize::MAX),
                    ) {
                        state.table = Some(self.train_with_pending(prefix, &raw_samples)?);
                    }
                }
            }
            seen.insert(id, text);
            ids.push(id);
        }
        if !batch.is_empty() {
            if !raw_samples.is_empty() {
                batch.insert(&self.space, key(prefix, MANIFEST), state.encode());
            }
            u32::try_from(batch.len())
                .map_err(|_| crate::invalid("dictionary batch", "too many WAL entries"))?;
        }
        Ok((
            ids,
            if raw_samples.is_empty() {
                None
            } else {
                state.table
            },
        ))
    }

    /// A staged row occupies its probe position before it becomes visible to Fjall.
    fn probe(
        &self,
        prefix: &[u8],
        text: &str,
        digest: [u8; 16],
        table: Option<&SymbolTable>,
        seen: &HashMap<u64, &str>,
    ) -> Result<(u64, bool)> {
        let first = first_id(digest);
        let mut id = first;
        loop {
            if let Some(&prior) = seen.get(&id) {
                if prior == text {
                    return Ok((id, true));
                }
            } else if let Some(bytes) = self.space.get(row_key(prefix, id)).map_err(io)? {
                let row = DictionaryRow::parse(&bytes).map_err(codec)?;
                if row.digest() == digest {
                    let loaded = if table.is_none() && row.version() == FSST_VERSION {
                        self.active_table(prefix)?
                    } else {
                        None
                    };
                    if row
                        .verified_text(table.or(loaded.as_deref()))
                        .map_err(codec)?
                        == text
                    {
                        return Ok((id, true));
                    }
                }
            } else {
                return Ok((id, false));
            }
            id = id.wrapping_add(1);
            if id == first {
                return Err(codec(DictionaryError::IdSpaceExhausted));
            }
        }
    }

    fn train_with_pending(&self, prefix: &[u8], pending: &[&[u8]]) -> Result<Arc<SymbolTable>> {
        let mut stored = Vec::new();
        for entry in self
            .space
            .prefix(key(prefix, ROW))
            .take(TRAINING_ROWS.saturating_sub(pending.len()))
        {
            let bytes = entry.value().map_err(io)?;
            let text = DictionaryRow::parse(&bytes)
                .map_err(codec)?
                .verified_text(None)
                .map_err(codec)?;
            stored.push(text.as_bytes()[..text.len().min(TRAINING_BYTES)].to_vec());
        }
        let mut corpus: Vec<_> = stored.iter().map(Vec::as_slice).collect();
        corpus.extend_from_slice(pending);
        Ok(Arc::new(SymbolTable::train(&corpus)))
    }

    /// Explicit bulk training activates V1 once. Existing rows and IDs are immutable.
    pub(crate) fn train(&self, db: &Database, prefix: &[u8], samples: &[&str]) -> Result<()> {
        let mut state = self.load_manifest(prefix)?;
        if state.table.is_some() {
            return Ok(());
        }
        if samples.iter().all(|sample| sample.is_empty()) {
            return Err(Error::InvalidInput {
                field: "dictionary samples",
                reason: "requires a nonempty training corpus".into(),
            });
        }
        let corpus: Vec<_> = samples.iter().map(|s| s.as_bytes()).collect();
        let table = Arc::new(SymbolTable::train(&corpus));
        state.table = Some(table.clone());
        let mut batch = db.batch().durability(Some(PersistMode::SyncAll));
        batch.insert(&self.space, key(prefix, MANIFEST), state.encode());
        batch.commit().map_err(io)?;
        self.cache_table(prefix, &table);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_common::TestDir as Directory;

    impl Directory {
        fn open(&self) -> (Database, DictionaryStore) {
            let db = Database::builder(&self.path).open().unwrap();
            let dict = db.keyspace("dict", Default::default).unwrap();
            (db, DictionaryStore::new(dict))
        }
    }

    fn version(store: &DictionaryStore, prefix: &[u8], id: u64) -> u8 {
        let row = store.space().get(row_key(prefix, id)).unwrap().unwrap();
        DictionaryRow::parse(&row).unwrap().version()
    }

    #[test]
    fn one_batch_promotes_once_and_preserves_positions_across_restart() {
        let dir = Directory::new();
        let scope = [7; 10];
        let unique: Vec<_> = (0..TRAINING_ROWS + 2).map(|n| format!("urn:{n}")).collect();
        let mut texts = vec![unique[0].as_str(); TRAINING_ROWS];
        texts.extend(unique.iter().map(String::as_str));
        texts.extend([unique[0].as_str(), unique[TRAINING_ROWS].as_str()]);
        let ids = {
            let (db, store) = dir.open();
            let before = db.seqno();
            let ids = store.intern_many(&db, &scope, &texts).unwrap();
            assert_eq!(
                db.seqno(),
                before + 1,
                "one WAL batch for rows and manifest"
            );
            assert_eq!(ids.len(), texts.len());
            assert!(ids[..TRAINING_ROWS].iter().all(|&id| id == ids[0]));
            let ordered = &ids[TRAINING_ROWS..TRAINING_ROWS + unique.len()];
            assert_eq!(
                version(&store, &scope, ordered[TRAINING_ROWS - 1]),
                RAW_VERSION
            );
            assert_eq!(
                version(&store, &scope, ordered[TRAINING_ROWS]),
                FSST_VERSION
            );
            assert_eq!(&ids[ids.len() - 2..], &[ordered[0], ordered[TRAINING_ROWS]]);
            assert_eq!(
                store.load_manifest(&scope).unwrap().raw_count as usize,
                TRAINING_ROWS
            );
            ids
        };
        let (db, store) = dir.open();
        store.validate(&scope).unwrap();
        let before = db.seqno();
        assert!(store.intern_many(&db, &scope, &[]).unwrap().is_empty());
        assert_eq!(store.intern_many(&db, &scope, &texts).unwrap(), ids);
        assert_eq!(
            db.seqno(),
            before,
            "empty batches and retries need no commit"
        );
        for (id, text) in ids.iter().zip(&texts) {
            assert_eq!(store.resolve(&scope, *id).unwrap(), *text);
        }
    }

    #[test]
    fn invalid_stored_row_rolls_back_the_whole_batch() {
        let dir = Directory::new();
        let (db, store) = dir.open();
        let scope = [8; 10];
        let id = store.intern(&db, &scope, "damaged").unwrap();
        store
            .space()
            .insert(row_key(&scope, id), b"invalid")
            .unwrap();
        let before = db.seqno();
        assert!(
            store
                .intern_many(&db, &scope, &["new row", "damaged"])
                .is_err()
        );
        assert_eq!(db.seqno(), before);
        assert!(
            !store
                .contains(&scope, first_id(fingerprint("new row")))
                .unwrap()
        );
        assert_eq!(store.load_manifest(&scope).unwrap().raw_count, 1);
    }

    #[test]
    fn warm_resolves_use_the_scope_table_and_still_verify_each_row() {
        let dir = Directory::new();
        let (db, store) = dir.open();
        let prefix = [7; 10];
        let text = "https://example.org/cache/one";
        store.train(&db, &prefix, &[text]).unwrap();
        assert!(store.cached_table(&prefix).is_some());
        let id = store.intern(&db, &prefix, text).unwrap();

        // Only the test fixture can modify an activated manifest. A warm read
        // uses the published table; a fresh reader must validate the disk copy.
        let mk = key(&prefix, MANIFEST);
        let mut bad = store.space().get(&mk).unwrap().unwrap().to_vec();
        *bad.last_mut().unwrap() ^= 1;
        store.space().insert(mk, bad).unwrap();
        assert_eq!(store.resolve(&prefix, id).unwrap(), text);
        assert!(store.validate(&prefix).is_err());
        let cold = DictionaryStore::new(store.space().clone());
        assert!(cold.resolve(&prefix, id).is_err());
        assert!(cold.cached_table(&prefix).is_none());

        let rk = row_key(&prefix, id);
        let mut row = store.space().get(&rk).unwrap().unwrap().to_vec();
        row[1] ^= 1; // plaintext digest
        store.space().insert(rk, row).unwrap();
        assert!(store.resolve(&prefix, id).is_err());
    }

    #[test]
    fn cold_validation_and_first_fork_lookup_share_the_verified_table() {
        let dir = Directory::new();
        let source = [8; 10];
        let fork = [9; 10];
        let text = "urn:sample:shared";
        let id;
        {
            let (db, store) = dir.open();
            store.train(&db, &source, &[text]).unwrap();
            id = store.intern(&db, &source, text).unwrap();
            let mut batch = db.batch().durability(Some(PersistMode::SyncAll));
            for (from, to) in [
                (key(&source, MANIFEST), key(&fork, MANIFEST)),
                (row_key(&source, id), row_key(&fork, id)),
            ] {
                let bytes = store.space().get(from).unwrap().unwrap();
                batch.insert(store.space(), to, bytes);
            }
            batch.commit().unwrap();
        }
        let (_db, store) = dir.open();
        store.validate(&source).unwrap();
        let shared = store.cached_table(&source).unwrap();
        assert!(store.cached_table(&fork).is_none());
        assert_eq!(store.resolve(&fork, id).unwrap(), text);
        assert!(Arc::ptr_eq(&shared, &store.cached_table(&fork).unwrap()));
    }

    #[test]
    fn dictionary_cold_restart_restores_raw_and_fsst_without_retraining() {
        let dir = Directory::new();
        let prefix = [1; 10];
        let rows: Vec<_> = (0..256)
            .map(|i| format!("https://example.org/entity/{i}"))
            .collect();
        let mut ids = Vec::new();
        {
            let (db, store) = dir.open();
            for text in &rows[..128] {
                ids.push(store.intern(&db, &prefix, text).unwrap());
            }
            assert!(store.load_manifest(&prefix).unwrap().table.is_none());
        }
        let (new_id, manifest);
        {
            let (db, store) = dir.open();
            store.validate(&prefix).unwrap();
            for text in &rows[128..] {
                ids.push(store.intern(&db, &prefix, text).unwrap());
            }
            assert!(store.load_manifest(&prefix).unwrap().table.is_some());
            assert_eq!(version(&store, &prefix, ids[0]), RAW_VERSION);
            // A duplicate of a V0 row keeps its ID after activation of V1.
            assert_eq!(store.intern(&db, &prefix, &rows[0]).unwrap(), ids[0]);
            new_id = store
                .intern(&db, &prefix, "https://example.org/entity/甲\0")
                .unwrap();
            assert_eq!(version(&store, &prefix, new_id), FSST_VERSION);
            manifest = store.space().get(key(&prefix, MANIFEST)).unwrap().unwrap();
        }
        let (db, store) = dir.open();
        store.validate(&prefix).unwrap();
        for (text, id) in rows.iter().zip(ids).rev() {
            assert_eq!(store.resolve(&prefix, id).unwrap(), *text);
        }
        assert_eq!(
            store.resolve(&prefix, new_id).unwrap(),
            "https://example.org/entity/甲\0"
        );
        let appended = store.intern(&db, &prefix, "new after cold start").unwrap();
        assert_eq!(version(&store, &prefix, appended), FSST_VERSION);
        assert_eq!(
            store.space().get(key(&prefix, MANIFEST)).unwrap().unwrap(),
            manifest
        );
    }

    #[test]
    fn dictionary_promotes_on_bytes_and_explicit_bulk_training() {
        let dir = Directory::new();
        let (db, store) = dir.open();
        let prefix = [2; 10];
        let big = "a".repeat(TRAINING_BYTES);
        let first = store.intern(&db, &prefix, &big).unwrap();
        assert_eq!(version(&store, &prefix, first), RAW_VERSION);
        assert!(store.load_manifest(&prefix).unwrap().table.is_none());
        store.intern(&db, &prefix, "second unique text").unwrap();
        assert!(store.load_manifest(&prefix).unwrap().table.is_some());

        let other = [3; 10];
        assert!(!store.contains(&other, first).unwrap());
        assert!(store.train(&db, &other, &[]).is_err());
        store
            .train(&db, &other, &["urn:alternate:a", "urn:alternate:b"])
            .unwrap();
        let id = store.intern(&db, &other, "urn:alternate:a\0").unwrap();
        assert_eq!(version(&store, &other, id), FSST_VERSION);
        assert_eq!(store.resolve(&other, id).unwrap(), "urn:alternate:a\0");
    }

    #[test]
    fn dictionary_restores_fsst_trained_on_repeated_and_trailing_nuls() {
        let dir = Directory::new();
        let prefix = [6; 10];
        let values = ["\0", "\0\0\0", "甲\0", "甲\0\0乙\0\0", "\0\0字\0尾\0"];
        let samples: Vec<_> = values.iter().map(|s| s.repeat(1024)).collect();
        let corpus: Vec<_> = samples.iter().map(String::as_str).collect();
        let table_bytes;
        let mut ids = Vec::new();
        {
            let (db, store) = dir.open();
            store.train(&db, &prefix, &corpus).unwrap();
            let state = store.load_manifest(&prefix).unwrap();
            table_bytes = state.table.unwrap().to_bytes();
            assert!(
                table_bytes[1..]
                    .as_chunks::<9>()
                    .0
                    .iter()
                    .any(|entry| { entry[1..=usize::from(entry[0])].contains(&0) })
            );
            for value in values {
                let id = store.intern(&db, &prefix, value).unwrap();
                assert_eq!(version(&store, &prefix, id), FSST_VERSION);
                ids.push(id);
            }
        }
        let (db, store) = dir.open();
        store.validate(&prefix).unwrap();
        assert_eq!(
            store
                .load_manifest(&prefix)
                .unwrap()
                .table
                .unwrap()
                .to_bytes(),
            table_bytes
        );
        for (value, id) in values.into_iter().zip(ids) {
            assert_eq!(store.resolve(&prefix, id).unwrap(), value);
            assert_eq!(store.intern(&db, &prefix, value).unwrap(), id);
        }
    }

    #[test]
    fn dictionary_retains_probed_ids_through_promotion_and_restart() {
        let dir = Directory::new();
        let prefix = [5; 10];
        let text = "a distinct string with an occupied initial bucket";
        let first = first_id(fingerprint(text));
        let id;
        {
            let (db, store) = dir.open();
            let occupant = store.intern(&db, &prefix, "collision occupant").unwrap();
            // Seed an occupied probe position without having to find a real 64-bit collision.
            let row = store
                .space()
                .get(row_key(&prefix, occupant))
                .unwrap()
                .unwrap();
            store.space().insert(row_key(&prefix, first), row).unwrap();
            id = store.intern(&db, &prefix, text).unwrap();
            assert_eq!(id, first.wrapping_add(1));
            store
                .train(&db, &prefix, &["representative sample", text])
                .unwrap();
        }
        let (db, store) = dir.open();
        assert_eq!(store.lookup(&prefix, text).unwrap(), Some(id));
        assert_eq!(store.intern(&db, &prefix, text).unwrap(), id);
        assert_eq!(store.resolve(&prefix, id).unwrap(), text);
        assert_eq!(store.resolve(&prefix, first).unwrap(), "collision occupant");
    }

    #[test]
    fn dictionary_rejects_corrupted_manifest_and_row() {
        let dir = Directory::new();
        let prefix = [4; 10];
        let (db, store) = dir.open();
        let id = store.intern(&db, &prefix, "immutable raw row").unwrap();
        let rk = row_key(&prefix, id);
        let mut row = store.space().get(&rk).unwrap().unwrap().to_vec();
        *row.last_mut().unwrap() ^= 1;
        store.space().insert(rk, row).unwrap();
        assert!(store.resolve(&prefix, id).is_err());
        let mk = key(&prefix, MANIFEST);
        let mut bad = store.space().get(&mk).unwrap().unwrap().to_vec();
        *bad.last_mut().unwrap() ^= 1;
        store.space().insert(mk, bad).unwrap();
        assert!(store.validate(&prefix).is_err());
    }
}
