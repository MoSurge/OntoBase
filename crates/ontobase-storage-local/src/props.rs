//! Immutable side-property blocks, scoped by the same tenant/branch prefix as facts.
use std::collections::BTreeSet;

use fjall::{Keyspace, OwnedWriteBatch};
use ontobase_traits::{
    Bytes, CommitEpoch, Error, PredId, PropertyBlock, PropsRef, Result, WriteBatch,
};

use crate::{backend, corrupt};

const HEADER: usize = 12; // first visible epoch (u64), number of fields (u32)
const SLOT: usize = 8; // PredId (u32), offset from the start of the payload (u32)

fn key(prefix: &[u8; 10], id: PropsRef) -> [u8; 18] {
    let mut key = [0; 18];
    key[..10].copy_from_slice(prefix);
    key[10..].copy_from_slice(&id.0.to_be_bytes());
    key
}

fn missing(id: PropsRef) -> Error {
    Error::NotFound {
        kind: "property block",
        key: id.0.to_string(),
    }
}

fn too_large() -> Error {
    Error::InvalidInput {
        field: "properties",
        reason: "encoded property block exceeds the 32-bit size limit".into(),
    }
}

fn encode(block: &PropertyBlock, commit: CommitEpoch) -> Result<Vec<u8>> {
    let directory_len = block.fields.len().checked_mul(SLOT).ok_or_else(too_large)?;
    let header_len = HEADER.checked_add(directory_len).ok_or_else(too_large)?;
    let total = block.fields.values().try_fold(header_len, |size, value| {
        size.checked_add(value.len()).ok_or_else(too_large)
    })?;
    u32::try_from(total).map_err(|_| too_large())?;
    let mut encoded = Vec::with_capacity(total);
    encoded.extend_from_slice(&commit.0.to_be_bytes());
    encoded.extend_from_slice(&(block.fields.len() as u32).to_be_bytes());
    let mut offset = 0_u32;
    for (predicate, value) in &block.fields {
        encoded.extend_from_slice(&predicate.to_be_bytes());
        encoded.extend_from_slice(&offset.to_be_bytes());
        offset += value.len() as u32;
    }
    for value in block.fields.values() {
        encoded.extend_from_slice(value);
    }
    Ok(encoded)
}

/// Called inside the local writer's critical section; the caller commits the whole batch.
pub(crate) fn stage(
    space: &Keyspace,
    batch: &mut OwnedWriteBatch,
    prefix: &[u8; 10],
    commit: CommitEpoch,
    writes: &WriteBatch,
) -> Result<()> {
    let mut available = BTreeSet::new();
    for block in &writes.properties {
        if !available.insert(block.id) {
            return Err(Error::InvalidInput {
                field: "properties",
                reason: format!("duplicate block ID {}", block.id.0),
            });
        }
        let key = key(prefix, block.id);
        let encoded = encode(block, commit)?;
        if let Some(existing) = space
            .get(key)
            .map_err(|e| backend("read property block", e))?
        {
            let saved = existing
                .get(8..)
                .ok_or_else(|| corrupt("truncated property block"))?;
            // Re-submitting identical contents preserves the original creation epoch.
            if saved != &encoded[8..] {
                return Err(Error::InvalidInput {
                    field: "properties",
                    reason: format!("property block {} is immutable", block.id.0),
                });
            }
        } else {
            batch.insert(space, key.as_slice(), encoded);
        }
    }
    for reference in writes
        .changes
        .iter()
        .filter_map(|change| change.fact.props_ref)
    {
        if available.insert(reference)
            && !space
                .contains_key(key(prefix, reference))
                .map_err(|e| backend("check property reference", e))?
        {
            return Err(missing(reference));
        }
    }
    Ok(())
}

pub(crate) fn read(
    space: &Keyspace,
    prefix: &[u8; 10],
    reference: PropsRef,
    field: PredId,
    at: CommitEpoch,
) -> Result<Option<Bytes>> {
    let stored = space
        .get(key(prefix, reference))
        .map_err(|e| backend("read property block", e))?
        .ok_or_else(|| missing(reference))?;
    lookup(Bytes::from_owner(stored), reference, field, at)
}

fn lookup(
    bytes: Bytes,
    reference: PropsRef,
    field: PredId,
    at: CommitEpoch,
) -> Result<Option<Bytes>> {
    let (epoch, rest) = bytes
        .split_first_chunk::<8>()
        .ok_or_else(|| corrupt("missing property block epoch"))?;
    let count = rest
        .first_chunk::<4>()
        .ok_or_else(|| corrupt("missing property count"))?;
    if u64::from_be_bytes(*epoch) > at.0 {
        return Err(missing(reference));
    }
    let count = u32::from_be_bytes(*count) as usize;
    let payload_start = count
        .checked_mul(SLOT)
        .and_then(|n| n.checked_add(HEADER))
        .ok_or_else(|| corrupt("invalid property directory size"))?;
    let directory = bytes
        .get(HEADER..payload_start)
        .ok_or_else(|| corrupt("truncated property directory"))?;
    let (slots, _) = directory.as_chunks::<SLOT>();
    let Ok(index) = slots.binary_search_by_key(&field.get(), |s| {
        u32::from_be_bytes([s[0], s[1], s[2], s[3]])
    }) else {
        return Ok(None);
    };
    let payload = bytes.slice(payload_start..);
    let offset = |s: &[u8; SLOT]| u32::from_be_bytes([s[4], s[5], s[6], s[7]]) as usize;
    let start = offset(&slots[index]);
    let end = slots.get(index + 1).map_or(payload.len(), offset);
    if start > end || end > payload.len() {
        return Err(corrupt("invalid property field offsets"));
    }
    Ok(Some(payload.slice(start..end)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn directory_is_sorted_big_endian_and_keeps_empty_fields() {
        let block = PropertyBlock {
            id: PropsRef(7),
            fields: BTreeMap::from([
                (PredId::new(u32::MAX), Bytes::from_static(b"\0z")),
                (PredId::new(1), Bytes::from_static(b"x")),
                (PredId::new(256), Bytes::new()),
            ]),
        };
        let epoch = CommitEpoch(9);
        let encoded = Bytes::from(encode(&block, epoch).unwrap());
        assert_eq!(&encoded[..HEADER], &[0, 0, 0, 0, 0, 0, 0, 9, 0, 0, 0, 3]);
        assert_eq!(
            &encoded[HEADER..HEADER + 3 * SLOT],
            &[
                0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 255, 255, 255, 255, 0, 0, 0, 1,
            ]
        );
        for (field, value) in &block.fields {
            assert_eq!(
                lookup(encoded.clone(), block.id, *field, epoch)
                    .unwrap()
                    .as_ref(),
                Some(value)
            );
        }
        assert_eq!(
            lookup(encoded, block.id, PredId::new(0), epoch).unwrap(),
            None
        );
    }

    #[test]
    fn truncated_directory_or_out_of_range_field_returns_an_error() {
        let mut data = [0; HEADER + SLOT];
        data[HEADER - 1] = 1; // One field, with zero payload bytes.
        data[HEADER + SLOT - 1] = 1; // Field offset exceeds payload size.
        for end in [0, HEADER - 1, HEADER, HEADER + SLOT] {
            assert!(
                lookup(
                    Bytes::copy_from_slice(&data[..end]),
                    PropsRef(1),
                    PredId::new(0),
                    CommitEpoch(1)
                )
                .is_err()
            );
        }
    }
}
