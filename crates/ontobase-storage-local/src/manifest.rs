use std::sync::Arc;

use crate::{backend, corrupt, invalid};
use ontobase_traits::*;

pub(crate) fn history_key(scope: &[u8; 10], epoch: CommitEpoch) -> Vec<u8> {
    [scope.as_slice(), &epoch.0.to_be_bytes()].concat()
}

pub(crate) fn encode(state: &SemanticSnapshot) -> Result<Vec<u8>> {
    let mut out = vec![2]; // v2 manifests are accompanied by an atomic journal entry.
    out.extend(state.schema.0.to_be_bytes());
    out.extend(state.segment_checkpoint.0.to_be_bytes());
    count(&mut out, state.segments.len())?;
    for segment in state.segments.iter() {
        out.extend(segment.0);
    }
    out.push(u8::from(state.lake.is_some()));
    if let Some(lake) = &state.lake {
        for v in [lake.objects, lake.stated_facts, lake.inferred_facts] {
            out.extend(v.to_be_bytes());
        }
    }
    Ok(out)
}

pub(crate) fn at(
    history: &fjall::Keyspace,
    scope: &[u8; 10],
    branch: &BranchName,
    at: CommitEpoch,
) -> Result<SemanticSnapshot> {
    let (key, data) = history
        .range(scope.to_vec()..=history_key(scope, at))
        .next_back()
        .map(fjall::Guard::into_inner)
        .transpose()
        .map_err(|e| backend("read manifest", e))?
        .ok_or_else(|| corrupt("branch manifest missing"))?;
    let suffix = key
        .strip_prefix(scope.as_slice())
        .ok_or_else(|| corrupt("manifest prefix"))?;
    let commit = CommitEpoch(u64::from_be_bytes(
        suffix.try_into().map_err(|_| corrupt("manifest key"))?,
    ));
    decode(branch, commit, &data)
}

pub(crate) fn decode(
    branch: &BranchName,
    commit: CommitEpoch,
    data: &[u8],
) -> Result<SemanticSnapshot> {
    let mut r = Reader(data);
    if !matches!(r.array::<1>()?, [1] | [2]) {
        return Err(corrupt("manifest version"));
    }
    let schema = SchemaEpoch(u64::from_be_bytes(r.array()?));
    let segment_checkpoint = CommitEpoch(u64::from_be_bytes(r.array()?));
    if segment_checkpoint > commit {
        return Err(corrupt("segment checkpoint beyond commit"));
    }
    let n = r.count()?;
    let segment_bytes = r.take(n.checked_mul(32).ok_or_else(|| corrupt("segment count"))?)?;
    let segments = segment_bytes
        .as_chunks::<32>()
        .0
        .iter()
        .copied()
        .map(SegmentId)
        .collect::<Vec<_>>();
    let lake = match r.array::<1>()? {
        [0] => None,
        [1] => Some(LakeSnapshots {
            objects: u64::from_be_bytes(r.array()?),
            stated_facts: u64::from_be_bytes(r.array()?),
            inferred_facts: u64::from_be_bytes(r.array()?),
        }),
        _ => return Err(corrupt("lake marker")),
    };
    r.finish()?;
    Ok(SemanticSnapshot {
        branch: branch.clone(),
        commit,
        schema,
        segment_checkpoint,
        segments: segments.into(),
        lake,
    })
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (field, rest) = self
            .0
            .split_at_checked(n)
            .ok_or_else(|| corrupt("truncated catalog record"))?;
        self.0 = rest;
        Ok(field)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?
            .try_into()
            .map_err(|_| corrupt("catalog field width"))
    }
    fn count(&mut self) -> Result<usize> {
        Ok(u32::from_be_bytes(self.array()?) as usize)
    }
    fn text(&mut self) -> Result<Arc<str>> {
        let n = self.count()?;
        std::str::from_utf8(self.take(n)?)
            .map(Arc::from)
            .map_err(|_| corrupt("catalog UTF-8"))
    }
    fn finish(self) -> Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(corrupt("trailing catalog bytes"))
        }
    }
}

fn count(buf: &mut Vec<u8>, n: usize) -> Result<()> {
    buf.extend(
        u32::try_from(n)
            .map_err(|_| invalid("catalog", "field length exceeds u32"))?
            .to_be_bytes(),
    );
    Ok(())
}
fn text(buf: &mut Vec<u8>, s: &str) -> Result<()> {
    count(buf, s.len())?;
    buf.extend(s.as_bytes());
    Ok(())
}

pub(crate) fn schema_key(tenant: TenantId, schema: SchemaEpoch) -> Vec<u8> {
    [tenant.0.to_be_bytes().as_slice(), &schema.0.to_be_bytes()].concat()
}
pub(crate) fn encode_schema(schema: &ImmutableTBox) -> Result<Vec<u8>> {
    let mut out = vec![1];
    count(&mut out, schema.concepts.len())?;
    for (id, name) in schema.concepts.iter() {
        out.extend(id.to_be_bytes());
        text(&mut out, name)?;
    }
    count(&mut out, schema.predicates.len())?;
    for p in schema.predicates.iter() {
        out.extend(p.id.to_be_bytes());
        text(&mut out, &p.name)?;
        match p.value_type {
            ValueType::Node => out.push(1),
            ValueType::Int64 => out.push(0x10),
            ValueType::Float64 => out.push(0x11),
            ValueType::TimestampNs => out.push(0x12),
            ValueType::Decimal128 { scale } => out.extend([0x13, scale.get()]),
            ValueType::Bool => out.push(0x14),
            ValueType::Utf8 => out.push(0x20),
            _ => return Err(invalid("value_type", "unsupported physical type")),
        }
    }
    Ok(out)
}

pub(crate) fn decode_schema(epoch: SchemaEpoch, data: &[u8]) -> Result<ImmutableTBox> {
    let mut r = Reader(data);
    if r.array::<1>()? != [1] {
        return Err(corrupt("schema version"));
    }
    let mut concepts = Vec::new();
    for _ in 0..r.count()? {
        let id = ConceptId::from_be_bytes(r.array()?).map_err(|e| backend("decode concept", e))?;
        concepts.push((id, r.text()?));
    }
    let mut predicates = Vec::new();
    for _ in 0..r.count()? {
        let id = PredId::from_be_bytes(r.array()?);
        let name = r.text()?;
        let value_type = match r.array::<1>()?[0] {
            1 => ValueType::Node,
            0x10 => ValueType::Int64,
            0x11 => ValueType::Float64,
            0x12 => ValueType::TimestampNs,
            0x13 => ValueType::Decimal128 {
                scale: DecimalScale::new(r.array::<1>()?[0])
                    .map_err(|e| backend("decode scale", e))?,
            },
            0x14 => ValueType::Bool,
            0x20 => ValueType::Utf8,
            _ => return Err(corrupt("unknown physical type")),
        };
        predicates.push(PredicateDefinition {
            id,
            name,
            value_type,
        });
    }
    r.finish()?;
    Ok(ImmutableTBox {
        epoch,
        concepts: concepts.into(),
        predicates: predicates.into(),
    })
}
