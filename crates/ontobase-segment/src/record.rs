//! Value encoding shared by the three hot indexes. Secondary postings carry
//! just enough information to select an interval before looking up its SPO row.

use std::sync::Arc;

use ontobase_traits::{
    ChangeKind, Confidence, FactChange, FactHandle, FactId, FactRecord, PolicyTagSet, PropsRef,
    Result, SpoKey, TenantId, TimestampNs, TrustTier, ValidInterval,
};

use super::{backend, corrupt, invalid};

const RETRACT: u8 = 1;
const OPEN_END: u8 = 2;
const HAS_PROPS: u8 = 4;

/// FactId | ValidEnd | flags. A separate open bit keeps Some(i64::MAX)
/// distinguishable from an unbounded end.
pub type Posting = [u8; 17];

pub fn posting(change: &FactChange) -> Posting {
    fact_posting(&change.fact, change.kind)
}
pub fn fact_posting(fact: &FactRecord, kind: ChangeKind) -> Posting {
    let mut bytes = [0; 17];
    bytes[..8].copy_from_slice(&fact.handle.id.to_be_bytes());
    let mut flags = 0;
    if let Some(end) = fact.valid.end() {
        bytes[8..16].copy_from_slice(&end.0.to_be_bytes());
    } else {
        flags |= OPEN_END;
    }
    if kind == ChangeKind::Retract {
        flags |= RETRACT;
    }
    if fact.props_ref.is_some() {
        flags |= HAS_PROPS;
    }
    bytes[16] = flags;
    bytes
}

fn put_len(out: &mut Vec<u8>, len: usize) -> Result<()> {
    let len = u32::try_from(len).map_err(|e| backend("encode fact metadata length", e))?;
    out.extend_from_slice(&len.to_be_bytes());
    Ok(())
}

fn put_str(out: &mut Vec<u8>, s: &str) -> Result<()> {
    put_len(out, s.len())?;
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

/// The variable-width policy slot contains trust, namespace and ordered tags.
/// The final flag byte and fixed reference slot can be read without decoding it.
pub fn primary(fact: &FactRecord, posting: &Posting) -> Result<Vec<u8>> {
    // Fjall stores value lengths as u32. Account for every length prefix before
    // allocating, including the fixed header, tag count and property trailer.
    let size = std::iter::once(&fact.handle.namespace)
        .chain(fact.handle.policy_tags.iter())
        .try_fold(16 + 2 + 1 + 4 + 9_u32, |sum, text| {
            sum.checked_add(4)?
                .checked_add(u32::try_from(text.len()).ok()?)
        })
        .ok_or_else(|| invalid("fact metadata", "encoded record exceeds 4 GiB limit"))?;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&posting[..16]);
    out.extend_from_slice(&fact.confidence.to_bits().to_be_bytes());
    out.push(match fact.handle.trust {
        TrustTier::SystemVerified => 0,
        TrustTier::UserDirect => 1,
        TrustTier::ExternalUntrusted => 2,
    });
    put_str(&mut out, &fact.handle.namespace)?;
    put_len(&mut out, fact.handle.policy_tags.len())?;
    for tag in fact.handle.policy_tags.iter() {
        put_str(&mut out, tag)?;
    }
    out.push(posting[16]);
    out.extend_from_slice(&fact.props_ref.map_or(0, |r| r.0).to_be_bytes());
    Ok(out)
}

pub fn primary_posting(value: &[u8]) -> Result<Posting> {
    if value.len() < 18 + 1 + 4 + 4 + 9 {
        return Err(corrupt("truncated primary fact"));
    }
    let mut posting = [0; 17];
    posting[..16].copy_from_slice(&value[..16]);
    posting[16] = value[value.len() - 9];
    Ok(posting)
}

pub fn fixed<const N: usize>(bytes: &[u8]) -> Result<[u8; N]> {
    bytes
        .try_into()
        .map_err(|_| corrupt("invalid fixed-width fact field"))
}

fn take<'a>(data: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (first, rest) = data
        .split_at_checked(n)
        .ok_or_else(|| corrupt("truncated policy slot"))?;
    *data = rest;
    Ok(first)
}

fn read_len(data: &mut &[u8]) -> Result<usize> {
    Ok(u32::from_be_bytes(fixed(take(data, 4)?)?) as usize)
}

fn read_str(data: &mut &[u8]) -> Result<Arc<str>> {
    let len = read_len(data)?;
    std::str::from_utf8(take(data, len)?)
        .map(Arc::from)
        .map_err(|e| backend("decode policy string", e))
}

pub fn interval(posting: &Posting, start: TimestampNs) -> Result<(ChangeKind, ValidInterval)> {
    let flags = posting[16];
    if flags & !(RETRACT | OPEN_END | HAS_PROPS) != 0 {
        return Err(corrupt("invalid fact flags"));
    }
    let end_bits = i64::from_be_bytes(fixed(&posting[8..16])?);
    let end = if flags & OPEN_END != 0 {
        if end_bits != 0 {
            return Err(corrupt("invalid open interval encoding"));
        }
        None
    } else {
        Some(TimestampNs(end_bits))
    };
    let op = if flags & RETRACT == 0 {
        ChangeKind::Insert
    } else {
        ChangeKind::Retract
    };
    Ok((op, ValidInterval::new(start, end)?))
}

pub fn decode_fact(
    value: &[u8],
    posting: &Posting,
    tenant: TenantId,
    key: SpoKey,
    valid: ValidInterval,
) -> Result<FactRecord> {
    if primary_posting(value)? != *posting {
        return Err(corrupt("secondary posting disagrees with its primary fact"));
    }
    let trailer = value.len() - 9;
    let mut policy = &value[19..trailer];
    let trust = match value[18] {
        0 => TrustTier::SystemVerified,
        1 => TrustTier::UserDirect,
        2 => TrustTier::ExternalUntrusted,
        _ => return Err(corrupt("unknown fact trust tier")),
    };
    let namespace = read_str(&mut policy)?;
    let n = read_len(&mut policy)?;
    let mut tags = PolicyTagSet::new();
    for _ in 0..n {
        let tag = read_str(&mut policy)?;
        if tags.last().is_some_and(|prior| prior >= &tag) {
            return Err(corrupt("unordered policy tags"));
        }
        tags.insert(tag);
    }
    if !policy.is_empty() {
        return Err(corrupt("trailing policy bytes"));
    }
    let props_id = u64::from_be_bytes(fixed(&value[trailer + 1..])?);
    let props_ref = if posting[16] & HAS_PROPS != 0 {
        Some(PropsRef(props_id))
    } else {
        if props_id != 0 {
            return Err(corrupt("invalid empty property reference"));
        }
        None
    };
    Ok(FactRecord {
        handle: FactHandle {
            id: FactId::from_be_bytes(fixed(&posting[..8])?)
                .map_err(|e| backend("decode fact id", e))?,
            tenant,
            namespace,
            kind: key.kind,
            trust,
            policy_tags: Arc::new(tags),
        },
        subject: key.subject,
        predicate: key.predicate,
        object: key.object,
        valid,
        confidence: Confidence::from_bits(u16::from_be_bytes(fixed(&value[16..18])?))?,
        props_ref,
    })
}
