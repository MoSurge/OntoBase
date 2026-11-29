//! Branch-local immutable dictionary rows and their WAL-backed codec manifest.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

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

/// Contains at most one immutable codec per distinct persisted table. Forks
/// whose tables have the same content share the reconstructed compressor.
pub(crate) struct DictionaryStore {
    space: Keyspace,
    tables: Mutex<HashMap<[u8; 32], Arc<SymbolTable>>>,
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
            tables: Mutex::default(),
        }
    }

    pub(crate) fn space(&self) -> &Keyspace {
        &self.space
    }

    pub(crate) fn validate(&self, prefix: &[u8]) -> Result<()> {
        self.load_manifest(prefix).map(|_| ())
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
                let mut cache = self
                    .tables
                    .lock()
                    .map_err(|_| corrupt("dictionary table cache poisoned"))?;
                if let Some(table) = cache.get(&digest) {
                    Some(table.clone())
                } else {
                    let table = Arc::new(SymbolTable::from_bytes(table_bytes).map_err(codec)?);
                    cache.insert(digest, table.clone());
                    Some(table)
                }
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
            self.load_manifest(prefix)?.table
        } else {
            None
        };
        Ok(row
            .verified_text(table.as_deref())
            .map_err(codec)?
            .into_owned())
    }

    /// Called under the same writer lock as branch cloning and fact commits.
    pub(crate) fn intern(&self, db: &Database, prefix: &[u8], text: &str) -> Result<u64> {
        DictionaryRow::check_size(text.len(), MAX_ROW_BYTES).map_err(codec)?;
        let mut state = self.load_manifest(prefix)?;
        let digest = fingerprint(text);
        let first = first_id(digest);
        let mut id = first;
        while let Some(bytes) = self.space.get(row_key(prefix, id)).map_err(io)? {
            let row = DictionaryRow::parse(&bytes).map_err(codec)?;
            if row.digest() == digest
                && row.verified_text(state.table.as_deref()).map_err(codec)? == text
            {
                return Ok(id);
            }
            id = id.wrapping_add(1);
            if id == first {
                return Err(codec(DictionaryError::IdSpaceExhausted));
            }
        }

        let row = DictionaryRow::encode(text, digest, state.table.as_deref(), MAX_ROW_BYTES)
            .map_err(codec)?;
        let mut batch = db.batch().durability(Some(PersistMode::SyncAll));
        if state.table.is_none() {
            state.raw_count = state
                .raw_count
                .checked_add(1)
                .ok_or_else(|| corrupt("raw row count overflow"))?;
            state.raw_bytes = state
                .raw_bytes
                .checked_add(text.len() as u64)
                .ok_or_else(|| corrupt("raw byte count overflow"))?;
            if ready_to_train(
                state.raw_count as usize,
                usize::try_from(state.raw_bytes).unwrap_or(usize::MAX),
            ) {
                let mut samples = Vec::new();
                for entry in self.space.prefix(key(prefix, ROW)).take(TRAINING_ROWS - 1) {
                    let bytes = entry.value().map_err(io)?;
                    let prior = DictionaryRow::parse(&bytes)
                        .map_err(codec)?
                        .verified_text(None)
                        .map_err(codec)?;
                    samples.push(prior.as_bytes()[..prior.len().min(TRAINING_BYTES)].to_vec());
                }
                let mut corpus: Vec<_> = samples.iter().map(Vec::as_slice).collect();
                corpus.push(&text.as_bytes()[..text.len().min(TRAINING_BYTES)]);
                state.table = Some(Arc::new(SymbolTable::train(&corpus)));
            }
            batch.insert(&self.space, key(prefix, MANIFEST), state.encode());
        }
        batch.insert(&self.space, row_key(prefix, id), row);
        batch.commit().map_err(io)?;
        Ok(id)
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
        state.table = Some(Arc::new(SymbolTable::train(&corpus)));
        let mut batch = db.batch().durability(Some(PersistMode::SyncAll));
        batch.insert(&self.space, key(prefix, MANIFEST), state.encode());
        batch.commit().map_err(io)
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
