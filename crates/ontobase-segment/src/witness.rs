//! Field version and authorization witnesses shared by OSEG and the branch WAL.
use super::{backend, corrupt, invalid, record};
use ontobase_traits::*;
#[derive(Clone, Copy)]
pub struct Cursor<'a>(pub &'a [u8]);
impl<'a> Cursor<'a> {
    pub fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let (value, rest) = self
            .0
            .split_at_checked(len)
            .ok_or_else(|| corrupt("truncated journal entry"))?;
        self.0 = rest;
        Ok(value)
    }
    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        record::fixed(self.take(N)?)
    }
    pub fn read_len(&mut self) -> Result<usize> {
        Ok(u32::from_be_bytes(self.array()?) as usize)
    }
    pub fn frame(&mut self) -> Result<&'a [u8]> {
        let len = self.read_len()?;
        self.take(len)
    }
    pub fn node(&mut self) -> Result<NodeId> {
        NodeId::from_be_bytes(self.array()?).map_err(|e| backend("decode journal node", e))
    }
    pub fn flag(&mut self) -> Result<bool> {
        match self.array()? {
            [1] => Ok(true),
            [0] => Ok(false),
            _ => Err(corrupt("invalid journal flag")),
        }
    }
}

pub fn frame(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    let len = u32::try_from(bytes.len()).map_err(|_| invalid("journal", "field too large"))?;
    out.extend(len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

pub fn write_fact(
    out: &mut Vec<u8>,
    tenant: TenantId,
    fact: &FactRecord,
    kind: ChangeKind,
) -> Result<()> {
    if fact.handle.tenant != tenant {
        return Err(Error::PermissionDenied);
    }
    out.push(match fact.handle.kind {
        FactKind::Stated => 0,
        FactKind::Inferred => 1,
    });
    out.extend(fact.subject.to_be_bytes());
    out.extend(fact.predicate.to_be_bytes());
    frame(out, fact.object.as_bytes())?;
    out.extend(fact.valid.start().0.to_be_bytes());
    let posting = record::fact_posting(fact, kind);
    frame(out, &record::primary(fact, &posting)?)
}
pub fn read_fact(input: &mut Cursor<'_>, tenant: TenantId) -> Result<FactChange> {
    let kind = match input.array()? {
        [0] => FactKind::Stated,
        [1] => FactKind::Inferred,
        _ => return Err(corrupt("invalid journal fact kind")),
    };
    let key = SpoKey {
        kind,
        subject: input.node()?,
        predicate: PredId::from_be_bytes(input.array()?),
        object: EncodedValue::from_bytes(input.frame()?)
            .map_err(|e| backend("decode journal object", e))?,
    };
    let start = TimestampNs(i64::from_be_bytes(input.array()?));
    let primary = input.frame()?;
    let posting = record::primary_posting(primary)?;
    let (kind, valid) = record::interval(&posting, start)?;
    Ok(FactChange {
        kind,
        fact: record::decode_fact(primary, &posting, tenant, key, valid)?,
    })
}

pub fn write_witness(out: &mut Vec<u8>, tenant: TenantId, field: &FieldChange) -> Result<()> {
    write_fact(out, tenant, &field.fact, ChangeKind::Insert)?;
    out.extend(field.model_id.to_be_bytes());
    match field.format {
        FieldFormat::Dense {
            dim,
            bit_width,
            metric: VectorMetric::SquaredL2,
        } => {
            if !(1..=65536).contains(&dim) || !(1..=4).contains(&bit_width) {
                return Err(invalid("vector metadata", "invalid dimension or bit width"));
            }
            out.push(1);
            out.extend(dim.to_be_bytes());
            out.extend([bit_width, 0]);
        }
        FieldFormat::Text => out.push(2),
    }
    Ok(())
}
pub fn read_witness(input: &mut Cursor<'_>, tenant: TenantId) -> Result<FieldChange> {
    let witness = read_fact(input, tenant)?;
    if witness.kind != ChangeKind::Insert {
        return Err(corrupt("retracted field witness"));
    }
    let model_id = u32::from_be_bytes(input.array()?);
    let format = match input.array()? {
        [1] => {
            let dim = u32::from_be_bytes(input.array()?);
            let [bit_width, metric] = input.array()?;
            if !(1..=65536).contains(&dim) || !(1..=4).contains(&bit_width) || metric != 0 {
                return Err(corrupt("invalid dense field format"));
            }
            FieldFormat::Dense {
                dim,
                bit_width,
                metric: VectorMetric::SquaredL2,
            }
        }
        [2] => FieldFormat::Text,
        _ => return Err(corrupt("unknown field format")),
    };
    Ok(FieldChange {
        fact: witness.fact,
        model_id,
        format,
        value: None,
    })
}
