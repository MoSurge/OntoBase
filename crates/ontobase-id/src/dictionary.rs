//! BLAKE3-128 dictionary lookup and independent FSST-coded UTF-8 values.

use std::collections::{HashMap, hash_map::Entry};
use std::str::Utf8Error;

use fsst::Compressor;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DictionaryError {
    #[error("unknown dictionary ID {0:#018x}")]
    UnknownId(u64),
    #[error("all dictionary IDs are in use")]
    IdSpaceExhausted,
    #[error("decoded dictionary value is invalid UTF-8")]
    InvalidUtf8(#[source] Utf8Error),
}

struct Row {
    fingerprint: [u8; 16],
    codes: Box<[u8]>,
}

/// In-memory dictionary for the `0x30` reference type. Each row is compressed
/// separately using one immutable symbol table shared by the dictionary.
///
/// By default the first insertion supplies the training sample. For bulk
/// ingestion, train on representative strings with [`Self::with_samples`].
#[derive(Default)]
pub struct StringDictionary {
    compressor: Option<Compressor>,
    rows: HashMap<u64, Row>,
}

impl StringDictionary {
    /// Train the shared FSST symbol table without inserting the sample strings.
    pub fn with_samples(samples: &[&str]) -> Self {
        if samples.is_empty() {
            return Self::default();
        }
        let corpus = samples.iter().map(|sample| sample.as_bytes()).collect();
        Self {
            compressor: Some(Compressor::train(&corpus)),
            rows: HashMap::new(),
        }
    }

    /// Return an existing ID on repeated inserts, or intern the exact UTF-8 bytes.
    pub fn intern(&mut self, text: &str) -> Result<u64, DictionaryError> {
        let mut fingerprint = [0; 16];
        fingerprint.copy_from_slice(&blake3::hash(text.as_bytes()).as_bytes()[..16]);
        self.intern_hashed(text, fingerprint)
    }

    fn intern_hashed(&mut self, text: &str, fingerprint: [u8; 16]) -> Result<u64, DictionaryError> {
        let compressor = self
            .compressor
            .get_or_insert_with(|| Compressor::train(&vec![text.as_bytes()]));
        let codes = compressor.compress(text.as_bytes());
        let mut prefix = [0; 8];
        prefix.copy_from_slice(&fingerprint[..8]);
        let first = u64::from_be_bytes(prefix);
        let mut id = first;
        loop {
            match self.rows.entry(id) {
                Entry::Vacant(slot) => {
                    slot.insert(Row {
                        fingerprint,
                        codes: codes.into_boxed_slice(),
                    });
                    return Ok(id);
                }
                Entry::Occupied(slot) => {
                    let row = slot.get();
                    // A fixed FSST table gives a lossless, deterministic encoding.
                    // Equal hashes alone cannot establish string equality.
                    if row.fingerprint == fingerprint && row.codes.as_ref() == codes.as_slice() {
                        return Ok(id);
                    }
                }
            }
            id = id.wrapping_add(1);
            if id == first {
                return Err(DictionaryError::IdSpaceExhausted);
            }
        }
    }

    /// Look up and decode exactly one row using its dictionary's symbol table.
    pub fn resolve(&self, id: u64) -> Result<String, DictionaryError> {
        let row = self.rows.get(&id).ok_or(DictionaryError::UnknownId(id))?;
        let compressor = self
            .compressor
            .as_ref()
            .ok_or(DictionaryError::UnknownId(id))?;
        let bytes = compressor.decompressor().decompress(&row.codes);
        String::from_utf8(bytes).map_err(|err| DictionaryError::InvalidUtf8(err.utf8_error()))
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
        let row_bytes: usize = dictionary.rows.values().map(|row| row.codes.len()).sum();
        assert!(row_bytes < values.iter().map(String::len).sum::<usize>());
        for n in 0..values.len() {
            let index = (73 * n) % values.len();
            assert_eq!(dictionary.resolve(ids[index]).unwrap(), values[index]);
        }
    }
}
