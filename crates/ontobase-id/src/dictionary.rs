//! BLAKE3-128 dictionary lookup and independent FSST-coded UTF-8 values.

mod format;

pub use format::{
    DictionaryRow, FSST_VERSION, RAW_VERSION, SymbolTable, TRAINING_BYTES, TRAINING_ROWS,
    fingerprint, first_id, ready_to_train,
};

use std::collections::HashMap;
use std::str::Utf8Error;

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DictionaryError {
    #[error("unknown dictionary ID {0:#018x}")]
    UnknownId(u64),
    #[error("all dictionary IDs are in use")]
    IdSpaceExhausted,
    #[error("decoded dictionary value is invalid UTF-8")]
    InvalidUtf8(#[source] Utf8Error),
    #[error("invalid FSST symbol table")]
    InvalidTable,
    #[error("invalid dictionary row or plaintext checksum")]
    InvalidRow,
    #[error("dictionary row exceeds the {max_bytes}-byte limit")]
    RowTooLong { max_bytes: usize },
}

/// In-memory dictionary for the `0x30` reference type. New dictionaries keep
/// raw rows until enough distinct input is available to train a shared table.
///
/// For bulk ingestion, train on representative strings with [`Self::with_samples`].
#[derive(Default)]
pub struct StringDictionary {
    table: Option<SymbolTable>,
    rows: HashMap<u64, Box<[u8]>>,
    sample_bytes: usize,
}

impl StringDictionary {
    /// Train the shared FSST symbol table without inserting the sample strings.
    pub fn with_samples(samples: &[&str]) -> Self {
        if samples.iter().all(|s| s.is_empty()) {
            return Self::default();
        }
        let corpus: Vec<_> = samples.iter().map(|sample| sample.as_bytes()).collect();
        Self {
            table: Some(SymbolTable::train(&corpus)),
            ..Self::default()
        }
    }

    /// Return an existing ID on repeated inserts, or intern the exact UTF-8 bytes.
    pub fn intern(&mut self, text: &str) -> Result<u64, DictionaryError> {
        self.intern_hashed(text, fingerprint(text))
    }

    fn intern_hashed(&mut self, text: &str, fingerprint: [u8; 16]) -> Result<u64, DictionaryError> {
        let first = first_id(fingerprint);
        let mut id = first;
        while let Some(bytes) = self.rows.get(&id) {
            let row = DictionaryRow::parse(bytes)?;
            if row.digest() == fingerprint && row.text(self.table.as_ref())? == text {
                return Ok(id);
            }
            id = id.wrapping_add(1);
            if id == first {
                return Err(DictionaryError::IdSpaceExhausted);
            }
        }
        self.rows.insert(
            id,
            DictionaryRow::encode(text, fingerprint, self.table.as_ref(), isize::MAX as usize)?
                .into_boxed_slice(),
        );
        if self.table.is_none() {
            self.sample_bytes = self.sample_bytes.saturating_add(text.len());
            if ready_to_train(self.rows.len(), self.sample_bytes) {
                // Every populated row is raw until the first table is installed.
                let samples: Vec<_> = self
                    .rows
                    .values()
                    .map(|row| &row[format::ROW_HEADER_BYTES..])
                    .collect();
                self.table = Some(SymbolTable::train(&samples));
            }
        }
        Ok(id)
    }

    /// Look up and decode exactly one row using its dictionary's symbol table.
    pub fn resolve(&self, id: u64) -> Result<String, DictionaryError> {
        let row = self.rows.get(&id).ok_or(DictionaryError::UnknownId(id))?;
        Ok(DictionaryRow::parse(row)?
            .text(self.table.as_ref())?
            .into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blake3_reference_and_embedded_nuls_round_trip() {
        let mut dictionary = StringDictionary::default();
        let empty = dictionary.intern("").unwrap();
        assert_eq!(empty, 0xaf13_49b9_f5f9_a1a6);
        for text in ["a\0", "a", "\0a", "a\0\0", "甲\0乙", "🦀", ""] {
            let id = dictionary.intern(text).unwrap();
            assert_eq!(dictionary.resolve(id).unwrap(), text);
            assert_eq!(dictionary.intern(text).unwrap(), id);
        }
        assert_eq!(dictionary.rows.len(), 7);
        assert_eq!(dictionary.resolve(0), Err(DictionaryError::UnknownId(0)));
    }

    #[test]
    fn truncated_and_full_hash_collisions_preserve_each_value() {
        let mut dictionary = StringDictionary::default();
        let first_hash = [0xff; 16];
        let mut same_prefix = first_hash;
        same_prefix[15] = 0x00;
        let first = dictionary.intern_hashed("one", first_hash).unwrap();
        let second = dictionary.intern_hashed("two", same_prefix).unwrap();
        let third = dictionary.intern_hashed("three", first_hash).unwrap();
        assert_eq!((first, second, third), (u64::MAX, 0, 1));
        for (expected, text, fingerprint) in [
            (first, "one", first_hash),
            (second, "two", same_prefix),
            (third, "three", first_hash),
        ] {
            assert_eq!(
                dictionary.intern_hashed(text, fingerprint).unwrap(),
                expected
            );
            assert_eq!(dictionary.resolve(expected).unwrap(), text);
        }
        assert_eq!(dictionary.rows.len(), 3);
    }

    #[test]
    fn trained_table_compresses_shared_prefixes_and_decodes_in_arbitrary_order() {
        let values: Vec<_> = (0..128)
            .map(|n| format!("https://example.org/resource/observation/{n}/temperature"))
            .collect();
        let samples: Vec<_> = values.iter().take(64).map(String::as_str).collect();
        let mut dictionary = StringDictionary::with_samples(&samples);
        let ids: Vec<_> = values
            .iter()
            .map(|v| dictionary.intern(v).unwrap())
            .collect();
        let row_bytes: usize = dictionary
            .rows
            .values()
            .map(|row| row.len() - format::ROW_HEADER_BYTES)
            .sum();
        assert!(row_bytes < values.iter().map(String::len).sum::<usize>());
        for n in 0..values.len() {
            let index = (73 * n) % values.len();
            assert_eq!(dictionary.resolve(ids[index]).unwrap(), values[index]);
        }
    }
}
