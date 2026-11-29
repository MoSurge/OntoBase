use std::borrow::Cow;
use std::collections::HashSet;

use fsst::{Compressor, CompressorBuilder, Symbol};

use super::DictionaryError;

pub const RAW_VERSION: u8 = 0;
pub const FSST_VERSION: u8 = 1;
pub const TRAINING_ROWS: usize = 256;
pub const TRAINING_BYTES: usize = 16 * 1024;
pub(super) const ROW_HEADER_BYTES: usize = 17;
const COMPRESSION_CHUNK: usize = 64 * 1024;

/// A single large first row still uses the raw format until a second distinct sample arrives.
pub fn ready_to_train(rows: usize, bytes: usize) -> bool {
    rows >= TRAINING_ROWS || (rows >= 2 && bytes >= TRAINING_BYTES)
}

pub fn fingerprint(text: &str) -> [u8; 16] {
    let mut digest = [0; 16];
    digest.copy_from_slice(&blake3::hash(text.as_bytes()).as_bytes()[..16]);
    digest
}

pub fn first_id(digest: [u8; 16]) -> u64 {
    let mut prefix = [0; 8];
    prefix.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(prefix)
}

/// Immutable FSST table shared by independently encoded rows.
pub struct SymbolTable(Compressor);

impl SymbolTable {
    pub fn train(samples: &[&[u8]]) -> Self {
        Self(Compressor::train(&samples.to_vec()))
    }

    /// Symbol count, followed in code order by (explicit length, 8 literal bytes).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + 9 * self.0.n_symbols());
        out.push(self.0.n_symbols() as u8);
        for (&symbol, &len) in self.0.symbol_table().iter().zip(self.0.symbol_lengths()) {
            out.push(len);
            out.extend_from_slice(&symbol.to_u64().to_le_bytes());
        }
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DictionaryError> {
        let (&count, entries) = bytes.split_first().ok_or(DictionaryError::InvalidTable)?;
        if entries.len() != usize::from(count) * 9 {
            return Err(DictionaryError::InvalidTable);
        }
        let mut symbols = Vec::with_capacity(usize::from(count));
        let mut lengths = Vec::with_capacity(usize::from(count));
        let mut unique = HashSet::with_capacity(usize::from(count));
        // Upstream rebuild_from requires code order 2..8,1 and collision-free
        // lookup slots. Check its insertion constraints before calling it on disk data.
        let mut validator = CompressorBuilder::new();
        let mut previous_rank = 0;
        for entry in entries.as_chunks::<9>().0 {
            let len = entry[0];
            let bytes = entry[1..]
                .try_into()
                .map_err(|_| DictionaryError::InvalidTable)?;
            let symbol = Symbol::from_slice(bytes);
            let rank = if len == 1 { 9 } else { len };
            if !(1..=8).contains(&len)
                || symbol.len() != usize::from(len)
                || rank < previous_rank
                || !unique.insert(symbol)
                || !validator.insert(symbol, usize::from(len))
            {
                return Err(DictionaryError::InvalidTable);
            }
            previous_rank = rank;
            symbols.push(symbol);
            lengths.push(len);
        }
        Ok(Self(Compressor::rebuild_from(symbols, lengths)))
    }
}

/// The row header binds the payload to its codec version and plaintext BLAKE3-128.
pub struct DictionaryRow<'a> {
    version: u8,
    digest: [u8; 16],
    payload: &'a [u8],
}

impl<'a> DictionaryRow<'a> {
    /// Check the plaintext length and the row header before hashing or allocating.
    pub fn check_size(plaintext_bytes: usize, max_bytes: usize) -> Result<(), DictionaryError> {
        if plaintext_bytes
            .checked_add(ROW_HEADER_BYTES)
            .is_none_or(|len| len > max_bytes)
        {
            return Err(DictionaryError::RowTooLong { max_bytes });
        }
        Ok(())
    }

    pub fn encode(
        text: &str,
        digest: [u8; 16],
        table: Option<&SymbolTable>,
        max_bytes: usize,
    ) -> Result<Vec<u8>, DictionaryError> {
        Self::check_size(text.len(), max_bytes)?;
        let capacity = if table.is_some() {
            text.len().min(COMPRESSION_CHUNK)
        } else {
            text.len()
        };
        let mut row = Vec::with_capacity(ROW_HEADER_BYTES + capacity);
        row.push(if table.is_some() {
            FSST_VERSION
        } else {
            RAW_VERSION
        });
        row.extend_from_slice(&digest);
        if let Some(table) = table {
            // FSST can emit two bytes per input byte. Chunking bounds its scratch
            // allocation and keeps row concatenation on FSST code boundaries.
            for chunk in text.as_bytes().chunks(COMPRESSION_CHUNK) {
                let encoded = table.0.compress(chunk);
                if encoded.len() > max_bytes - row.len() {
                    return Err(DictionaryError::RowTooLong { max_bytes });
                }
                row.extend_from_slice(&encoded);
            }
        } else {
            row.extend_from_slice(text.as_bytes());
        }
        Ok(row)
    }

    pub fn parse(bytes: &'a [u8]) -> Result<Self, DictionaryError> {
        let (header, payload) = bytes
            .split_at_checked(ROW_HEADER_BYTES)
            .ok_or(DictionaryError::InvalidRow)?;
        let version = header[0];
        if !matches!(version, RAW_VERSION | FSST_VERSION) {
            return Err(DictionaryError::InvalidRow);
        }
        let digest = header[1..]
            .try_into()
            .map_err(|_| DictionaryError::InvalidRow)?;
        Ok(Self {
            version,
            digest,
            payload,
        })
    }

    pub fn version(&self) -> u8 {
        self.version
    }
    pub fn digest(&self) -> [u8; 16] {
        self.digest
    }

    pub(super) fn text(
        &self,
        table: Option<&SymbolTable>,
    ) -> Result<Cow<'a, str>, DictionaryError> {
        if self.version == RAW_VERSION {
            return std::str::from_utf8(self.payload)
                .map(Cow::Borrowed)
                .map_err(DictionaryError::InvalidUtf8);
        }
        let table = table.ok_or(DictionaryError::InvalidTable)?;
        let mut codes = self.payload.iter().copied();
        while let Some(code) = codes.next() {
            if code == 255 {
                if codes.next().is_none() {
                    return Err(DictionaryError::InvalidRow);
                }
            } else if usize::from(code) >= table.0.n_symbols() {
                return Err(DictionaryError::InvalidRow);
            }
        }
        let raw = table.0.decompressor().decompress(self.payload);
        String::from_utf8(raw)
            .map(Cow::Owned)
            .map_err(|err| DictionaryError::InvalidUtf8(err.utf8_error()))
    }

    /// Check the plaintext checksum after decoding a row from persistent storage.
    pub fn verified_text(
        &self,
        table: Option<&SymbolTable>,
    ) -> Result<Cow<'a, str>, DictionaryError> {
        let text = self.text(table)?;
        if fingerprint(&text) != self.digest {
            return Err(DictionaryError::InvalidRow);
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_table_and_invalid_codes_return_errors() {
        for table in [&[][..], &[1, 3], &[1, 2, 0, 0, 0, 0, 0, 0, 0, 0]] {
            assert!(matches!(
                SymbolTable::from_bytes(table),
                Err(DictionaryError::InvalidTable)
            ));
        }
        // Wrong code order, duplicate code, and colliding three-byte prefixes
        // must all be rejected before the upstream rebuild assertions.
        for symbols in [
            [b"a".as_slice(), b"bc".as_slice()],
            [b"a".as_slice(), b"a".as_slice()],
            [b"abc".as_slice(), b"abcd".as_slice()],
        ] {
            let mut bytes = vec![2];
            for symbol in symbols {
                bytes.push(symbol.len() as u8);
                let mut padded = [0; 8];
                padded[..symbol.len()].copy_from_slice(symbol);
                bytes.extend_from_slice(&padded);
            }
            assert!(matches!(
                SymbolTable::from_bytes(&bytes),
                Err(DictionaryError::InvalidTable)
            ));
        }
        let empty = SymbolTable::from_bytes(&[0]).unwrap();
        for code in [0, 255] {
            let mut row = vec![0; ROW_HEADER_BYTES];
            row[0] = FSST_VERSION;
            row.push(code);
            assert!(matches!(
                DictionaryRow::parse(&row)
                    .unwrap()
                    .verified_text(Some(&empty)),
                Err(DictionaryError::InvalidRow)
            ));
        }
    }

    #[test]
    fn row_size_limit_includes_header_and_fsst_escapes() {
        let limit = u32::MAX as usize;
        assert!(DictionaryRow::check_size(limit - ROW_HEADER_BYTES, limit).is_ok());
        assert!(DictionaryRow::check_size(limit - ROW_HEADER_BYTES + 1, limit).is_err());
        assert!(DictionaryRow::check_size(usize::MAX, limit).is_err());
        let empty = SymbolTable::from_bytes(&[0]).unwrap();
        let max_bytes = ROW_HEADER_BYTES + 1;
        assert!(DictionaryRow::encode("x", fingerprint("x"), None, max_bytes).is_ok());
        assert_eq!(
            DictionaryRow::encode("x", fingerprint("x"), Some(&empty), max_bytes),
            Err(DictionaryError::RowTooLong { max_bytes }),
        );
        // A 64 KiB compression boundary cuts through a three-byte UTF-8 scalar.
        let text = "甲".repeat(COMPRESSION_CHUNK / 3 + 3);
        let row = DictionaryRow::encode(&text, fingerprint(&text), Some(&empty), limit).unwrap();
        assert_eq!(
            DictionaryRow::parse(&row)
                .unwrap()
                .verified_text(Some(&empty))
                .unwrap(),
            text,
        );
    }
}
