//! Iceberg statistics file containing deterministic, scoped field Bloom filters.
use super::WireResult;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) type Fields = BTreeMap<(i32, Option<u32>), Vec<Vec<u8>>>;

pub(super) const TYPE: &str = "org.ontobase.field-bloom.v1";

fn slots(value: &[u8], bits: usize) -> impl Iterator<Item = usize> {
    let digest = blake3::derive_key("OntoBase/Puffin/Bloom/v1", value);
    let mut a = [0; 8];
    a.copy_from_slice(&digest[..8]);
    let mut b = [0; 8];
    b.copy_from_slice(&digest[8..16]);
    let first = u64::from_le_bytes(a);
    let step = u64::from_le_bytes(b) | 1;
    (0..7).map(move |i| first.wrapping_add(step.wrapping_mul(i)) as usize % bits)
}

pub(super) fn build(
    uuid: &str,
    domain: &str,
    snap: i64,
    seq: i64,
    fields: &Fields,
) -> WireResult<(Vec<u8>, Value, usize)> {
    let mut bytes = b"PFA1".to_vec();
    let mut blobs = Vec::new();
    let mut metadata = Vec::new();
    for (&(field, path), values) in fields {
        let bits = values
            .len()
            .checked_mul(12)
            .and_then(|v| v.max(64).checked_next_power_of_two())
            .ok_or("Bloom size")?;
        let mut filter = vec![0; bits / 8];
        for v in values {
            for slot in slots(v, bits) {
                filter[slot / 8] |= 1 << (slot % 8);
            }
        }
        let mut descriptor = json!({"type":TYPE,"fields":[field],"snapshot-id":snap,"sequence-number":seq,
            "properties":{"table-uuid":uuid,"domain":domain,"hash":"blake3-derive/OntoBase/Puffin/Bloom/v1","probes":"7","bits":bits.to_string(),"encoding":"leaves:be64(metadata_length)||variant_metadata||variant_value"}});
        if let Some(p) = path {
            descriptor["properties"]["predicate"] = json!(p.to_string());
            descriptor["properties"]["path"] = json!(format!("p_{p:08x}"));
        }
        let mut blob = descriptor.clone();
        blob["offset"] = json!(bytes.len());
        blob["length"] = json!(filter.len());
        bytes.extend_from_slice(&filter);
        blobs.push(blob);
        metadata.push(descriptor);
    }
    let footer = serde_json::to_vec(&json!({"blobs":blobs}))?;
    bytes.extend(b"PFA1");
    bytes.extend(&footer);
    bytes.extend(u32::try_from(footer.len())?.to_le_bytes());
    bytes.extend([0; 4]);
    bytes.extend(b"PFA1");
    Ok((bytes, json!(metadata), footer.len() + 16))
}

/// An optional hint is usable only with authenticated bytes and exact field binding.
pub(super) fn hint(
    file: &[u8],
    hash: blake3::Hash,
    snap: u64,
    field: i32,
    path: Option<u32>,
    value: &[u8],
) -> Option<bool> {
    if blake3::hash(file) != hash || !file.starts_with(b"PFA1") || !file.ends_with(b"PFA1") {
        return None;
    }
    let n = file.len();
    let footer = u32::from_le_bytes(
        file.get(n.checked_sub(12)?..n.checked_sub(8)?)?
            .try_into()
            .ok()?,
    ) as usize;
    let start = n.checked_sub(12 + footer)?;
    let json: Value = serde_json::from_slice(file.get(start..n - 12)?).ok()?;
    for blob in json["blobs"].as_array()? {
        if blob["type"] != TYPE
            || blob["snapshot-id"] != snap
            || blob["fields"] != json!([field])
            || blob["properties"]["predicate"].as_str() != path.map(|p| p.to_string()).as_deref()
        {
            continue;
        }
        let off = usize::try_from(blob["offset"].as_u64()?).ok()?;
        let len = usize::try_from(blob["length"].as_u64()?).ok()?;
        if len == 0 || off < 4 || off.checked_add(len)? > start.checked_sub(4)? {
            return None;
        }
        let b = file.get(off..off + len)?;
        return Some(
            slots(value, len.checked_mul(8)?).all(|slot| b[slot / 8] & (1 << (slot % 8)) != 0),
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_present_and_ten_thousand_absent() {
        let values = (0u64..1000).map(|v| v.to_be_bytes().to_vec()).collect();
        let (file, _, footer) = build(
            "uuid",
            "policy",
            3,
            2,
            &BTreeMap::from([((1, None), values)]),
        )
        .unwrap();
        let bloom = &file[4..file.len() - footer];
        let contains = |i: u64| {
            slots(&i.to_be_bytes(), bloom.len() * 8).all(|s| bloom[s / 8] & (1 << (s % 8)) != 0)
        };
        let misses = (0..1000).filter(|v| !contains(*v)).count();
        let false_positives = (1000..11000).filter(|v| contains(*v)).count();
        println!(
            "puffin positives=1000 false_negatives={misses} absent=10000 false_positives={false_positives}"
        );
        assert_eq!(misses, 0);
        assert!(false_positives < 200);
    }
}
