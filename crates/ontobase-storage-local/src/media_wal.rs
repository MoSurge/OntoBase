//! Version 2 WAL records frame each field so recovery can skip vector payloads.
use crate::{
    LocalStorage, check_value_size, corrupt, invalid,
    media::{SlotKey, Specs, slot_key},
};
use ontobase_segment::witness::{Cursor, frame, read_fact, write_fact};
use ontobase_traits::media_v2::{FieldChange, FieldFormat, FieldValue, MediaBatch, Modality};
use ontobase_traits::{ChangeKind, Result, TenantId};
use std::sync::Arc;

fn count(out: &mut Vec<u8>, n: usize) -> Result<()> {
    out.extend(
        u32::try_from(n)
            .map_err(|_| invalid("media journal", "count exceeds limit"))?
            .to_be_bytes(),
    );
    Ok(())
}

pub(super) fn encode(tenant: TenantId, media: &MediaBatch, specs: &Specs) -> Result<Vec<u8>> {
    let mut out = vec![2];
    count(&mut out, media.nodes.len())?;
    for (n, alive) in &media.nodes {
        out.extend(n.to_be_bytes());
        out.push(u8::from(*alive));
    }
    count(&mut out, media.fields.len())?;
    for field in &media.fields {
        let mut row = Vec::new();
        write_fact(&mut row, tenant, &field.fact, ChangeKind::Insert)?;
        row.extend(field.model_id.to_be_bytes());
        row.push(field.format.modality().witness_tag());
        if field.format != FieldFormat::Text {
            let spec = specs
                .get(&slot_key(field))
                .ok_or_else(|| corrupt("missing journal definition"))?;
            row.extend(spec.digest());
        }
        row.push(u8::from(field.value.is_some()));
        match &field.value {
            None => {}
            Some(FieldValue::Text(t)) if field.format == FieldFormat::Text => {
                row.extend(t.as_bytes())
            }
            Some(FieldValue::Dense(v)) if field.format.modality() == Modality::Dense => {
                write_vector(&mut row, v)
            }
            Some(FieldValue::MultiVector(v))
                if field.format.modality() == Modality::MultiVector =>
            {
                count(&mut row, v.len())?;
                for token in v.iter() {
                    write_vector(&mut row, token);
                }
            }
            Some(FieldValue::Binary(b)) if field.format.modality() == Modality::Binary => {
                row.extend(b.as_ref())
            }
            _ => return Err(invalid("media journal", "value does not match modality")),
        }
        frame(&mut out, &row)?;
    }
    check_value_size("media journal", out.len())?;
    Ok(out)
}
fn write_vector(out: &mut Vec<u8>, v: &[f32]) {
    for x in v {
        out.extend(x.to_be_bytes());
    }
}
fn read_vector(c: &mut Cursor<'_>, dim: u32) -> Result<Arc<[f32]>> {
    let n = (dim as usize)
        .checked_mul(4)
        .ok_or_else(|| corrupt("vector size overflow"))?;
    let values = c
        .take(n)?
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(f32::from_be_bytes)
        .collect::<Vec<_>>();
    Ok(values.into())
}
fn read_value(c: &mut Cursor<'_>, format: FieldFormat) -> Result<FieldValue> {
    Ok(match format {
        FieldFormat::Dense { dim, .. } | FieldFormat::Matryoshka { dim, .. } => {
            FieldValue::Dense(read_vector(c, dim)?)
        }
        FieldFormat::Text => {
            let bytes = c.take(c.0.len())?;
            FieldValue::Text(
                std::str::from_utf8(bytes)
                    .map_err(|_| corrupt("invalid journal UTF-8"))?
                    .into(),
            )
        }
        FieldFormat::Binary { bits, .. } => {
            FieldValue::Binary(c.take((bits as usize).div_ceil(64) * 8)?.into())
        }
        FieldFormat::MultiVector { token_dim, .. } => {
            let n = c.read_len()?;
            let size = n
                .checked_mul(token_dim as usize)
                .and_then(|k| k.checked_mul(4))
                .ok_or_else(|| corrupt("multi-vector size overflow"))?;
            if n == 0 || size != c.0.len() {
                return Err(corrupt("invalid token count"));
            }
            FieldValue::MultiVector(
                (0..n)
                    .map(|_| read_vector(c, token_dim))
                    .collect::<Result<Vec<_>>>()?
                    .into(),
            )
        }
        _ => return Err(corrupt("unknown slot format")),
    })
}

impl LocalStorage {
    pub(crate) fn decode_media_v2(
        &self,
        scope: &[u8; 10],
        tenant: TenantId,
        bytes: &[u8],
    ) -> Result<MediaBatch> {
        let mut c = Cursor(bytes);
        if c.array::<1>()? != [2] {
            return Err(corrupt("unknown media journal version"));
        }
        let mut media = MediaBatch::default();
        for _ in 0..c.read_len()? {
            media.nodes.push((c.node()?, c.flag()?));
        }
        let mut specs = Specs::new();
        for _ in 0..c.read_len()? {
            let mut row = Cursor(c.frame()?);
            let fact = read_fact(&mut row, tenant)?;
            if fact.kind != ChangeKind::Insert {
                return Err(corrupt("invalid stored row witness"));
            }
            let model_id = u32::from_be_bytes(row.array()?);
            let modality = match row.array::<1>()? {
                [1] => Modality::Dense,
                [2] => Modality::Text,
                [3] => Modality::MultiVector,
                [4] => Modality::Binary,
                _ => return Err(corrupt("unknown journal modality")),
            };
            let key: SlotKey = (fact.fact.predicate, model_id, modality);
            let format = if modality == Modality::Text {
                FieldFormat::Text
            } else {
                let expected = row.array::<32>()?;
                let spec = match specs.entry(key) {
                    std::collections::btree_map::Entry::Occupied(v) => v.into_mut(),
                    std::collections::btree_map::Entry::Vacant(v) => v.insert(
                        self.registered_slot(scope, key)?
                            .ok_or_else(|| corrupt("journal definition missing"))?,
                    ),
                };
                if spec.digest() != expected {
                    return Err(corrupt("journal definition digest mismatch"));
                }
                spec.format
            };
            let value = if row.flag()? {
                Some(read_value(&mut row, format)?)
            } else {
                None
            };
            if !row.0.is_empty() {
                return Err(corrupt("trailing field bytes"));
            }
            let field = FieldChange {
                fact: fact.fact,
                model_id,
                format,
                value,
            };
            if let Some(spec) = specs.get(&key) {
                spec.validate_field(&field)
                    .map_err(|_| corrupt("invalid stored vector row"))?;
            }
            media.fields.push(field);
        }
        if !c.0.is_empty() {
            return Err(corrupt("trailing media journal"));
        }
        Ok(media)
    }
}
