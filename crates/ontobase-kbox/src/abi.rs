use ontobase_traits::{
    Bytes, ChangeKind, EncodedValue, FactId, NodeId, PredId, Result, TimestampNs, ValidInterval,
};

use crate::SandboxFault;

/// Candidate payloads cannot name a tenant, principal, security label,
/// confidence or fact kind. The host supplies these after decoding.
#[derive(Debug, Clone)]
pub struct CandidateEffect {
    pub kind: ChangeKind,
    pub id: FactId,
    pub subject: NodeId,
    pub predicate: PredId,
    pub object: EncodedValue,
    pub valid: ValidInterval,
}

/// Canonical OBK1 bytes. Integers other than the Wasm call ABI use big endian.
pub fn encode_candidate(receipt: &[u8], effects: &[CandidateEffect]) -> Result<Vec<u8>> {
    let length = u32::try_from(receipt.len()).map_err(|_| SandboxFault::Output)?;
    let count = u32::try_from(effects.len()).map_err(|_| SandboxFault::Output)?;
    let mut bytes = Vec::from(&b"OBK1"[..]);
    bytes.extend(length.to_be_bytes());
    bytes.extend(receipt);
    bytes.extend(count.to_be_bytes());
    for effect in effects {
        bytes.push(match effect.kind {
            ChangeKind::Insert => 0,
            ChangeKind::Retract => 1,
        });
        bytes.extend(effect.id.to_be_bytes());
        bytes.extend(effect.subject.to_be_bytes());
        bytes.extend(effect.predicate.to_be_bytes());
        bytes.push(effect.object.as_bytes().len() as u8);
        bytes.extend(effect.object.as_bytes());
        bytes.extend(effect.valid.start().0.to_be_bytes());
        bytes.push(u8::from(effect.valid.end().is_some()));
        if let Some(end) = effect.valid.end() {
            bytes.extend(end.0.to_be_bytes());
        }
    }
    Ok(bytes)
}

fn word<const N: usize>(bytes: &mut &[u8]) -> Result<[u8; N]> {
    bytes
        .split_off(..N)
        .and_then(|s| s.try_into().ok())
        .ok_or(SandboxFault::Abi.into())
}

pub(crate) fn decode_candidate(
    bytes: Bytes,
    max_effects: usize,
) -> Result<(Bytes, Vec<CandidateEffect>)> {
    let mut cursor = bytes.as_ref();
    if word::<4>(&mut cursor)? != *b"OBK1" {
        return Err(SandboxFault::Abi.into());
    }
    let length = u32::from_be_bytes(word(&mut cursor)?) as usize;
    let receipt = cursor.split_off(..length).ok_or(SandboxFault::Abi)?;
    let count = u32::from_be_bytes(word(&mut cursor)?) as usize;
    if count > max_effects {
        return Err(SandboxFault::Output.into());
    }
    // A minimal effect includes a two-byte Boolean object and no end timestamp.
    if count > cursor.len() / 33 {
        return Err(SandboxFault::Abi.into());
    }
    let mut effects = Vec::with_capacity(count);
    for _ in 0..count {
        let kind = match word::<1>(&mut cursor)? {
            [0] => ChangeKind::Insert,
            [1] => ChangeKind::Retract,
            _ => return Err(SandboxFault::Abi.into()),
        };
        let id = FactId::from_be_bytes(word(&mut cursor)?).map_err(|_| SandboxFault::Abi)?;
        let subject = NodeId::from_be_bytes(word(&mut cursor)?).map_err(|_| SandboxFault::Abi)?;
        let predicate = PredId::from_be_bytes(word(&mut cursor)?);
        let [length] = word(&mut cursor)?;
        let raw = cursor
            .split_off(..usize::from(length))
            .ok_or(SandboxFault::Abi)?;
        let object = EncodedValue::from_bytes(raw).map_err(|_| SandboxFault::Abi)?;
        let start = TimestampNs(i64::from_be_bytes(word(&mut cursor)?));
        let end = match word::<1>(&mut cursor)? {
            [0] => None,
            [1] => Some(TimestampNs(i64::from_be_bytes(word(&mut cursor)?))),
            _ => return Err(SandboxFault::Abi.into()),
        };
        effects.push(CandidateEffect {
            kind,
            id,
            subject,
            predicate,
            object,
            valid: ValidInterval::new(start, end)?,
        });
    }
    if !cursor.is_empty() {
        return Err(SandboxFault::Abi.into());
    }
    Ok((bytes.slice_ref(receipt), effects))
}
