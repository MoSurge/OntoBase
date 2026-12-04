use super::*;

pub struct SlotRow<'a> {
    pub ordinal: LocalOrdinal,
    pub change: &'a FieldChange,
}
pub struct SlotField<'a> {
    pub spec: &'a SlotSpec,
    pub rows: Vec<SlotRow<'a>>,
}

/// Serialize complete sections in canonical slot and field version order.
pub fn encode_slots(
    tenant: TenantId,
    node_count: u32,
    fields: &[SlotField<'_>],
) -> SegmentResult<Vec<ExtensionBlock>> {
    if fields.is_empty() {
        return Ok(Vec::new());
    }
    let mut blobs: [Vec<u8>; 6] = Default::default();
    let mut meta = vec![0; HEADER];
    meta[..8].copy_from_slice(b"VEC3\0\x03\0\xc0");
    meta[8..12].copy_from_slice(
        &u32::try_from(fields.len())
            .map_err(|_| TooLarge)?
            .to_be_bytes(),
    );
    let mut order = fields.iter().collect::<Vec<_>>();
    let key = |s: &SlotSpec| (s.predicate, s.model_id, s.format.modality());
    order.sort_by_key(|f| key(f.spec));
    if order.windows(2).any(|v| key(v[0].spec) == key(v[1].spec)) {
        return Err(Invalid("duplicate revision 3 slot"));
    }
    let mut total = 0usize;
    for field in order {
        let spec = field.spec;
        let n = u32::try_from(field.rows.len()).map_err(|_| TooLarge)?;
        total = total.checked_add(n as usize).ok_or(TooLarge)?;
        for v in &mut blobs {
            align(v)?;
        }
        let offsets = blobs.each_ref().map(Vec::len);
        let [rows, codes, nav, raw, witnesses, params] = &mut blobs;
        let mut ordered = field.rows.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|r| (r.ordinal, r.change.fact.valid.start()));
        let mut prior = None;
        let mut builder = navigation::Builder::new(if spec.bits != 0 { n as usize } else { 0 });
        let rotation = (spec.bits != 0)
            .then(|| quant::Rotation::new(spec.index_dim as usize, spec.rotation_seed));
        let mut rotated = Vec::new();
        let mut scratch = Vec::new();
        for input in ordered {
            let field = input.change;
            spec.validate_field(field)?;
            let start = field.fact.valid.start();
            let key = (input.ordinal, start);
            if input.ordinal.0 >= node_count || prior == Some(key) {
                return Err(Invalid("duplicate or invalid slot owner"));
            }
            prior = Some(key);
            let value = field
                .value
                .as_ref()
                .ok_or(Invalid("retracted field in immutable slot"))?;
            let (norm, factor) = if let Some(rotation) = &rotation {
                rotation.apply(&spec.coarse(value, false)?, &mut rotated);
                builder.push(&rotated);
                quant::encode(&rotated, spec.bits, codes, &mut scratch)
            } else {
                (0., 0.)
            };
            align(raw)?;
            let raw_offset = (raw.len() - offsets[3]) as u64;
            let count = match value {
                FieldValue::Dense(v) => {
                    raw.extend(v.iter().flat_map(|v| v.to_be_bytes()));
                    1
                }
                FieldValue::MultiVector(tokens) => {
                    for t in tokens.iter() {
                        raw.extend(t.iter().flat_map(|v| v.to_be_bytes()));
                    }
                    tokens.len() as u32
                }
                FieldValue::Binary(v) => {
                    raw.extend(v.iter().copied());
                    1
                }
                _ => return Err(Invalid("invalid revision 3 payload")),
            };
            let pos = witnesses.len();
            witness::write_fact(witnesses, tenant, &field.fact, ChangeKind::Insert)
                .map_err(physical)?;
            witnesses.extend(spec.model_id.to_be_bytes());
            witnesses.extend([
                spec.format.modality().witness_tag(),
                spec.metric.witness_tag(),
            ]);
            witnesses.extend(spec.digest());
            let width = u32::try_from(witnesses.len() - pos).map_err(|_| TooLarge)?;
            rows.extend(input.ordinal.0.to_be_bytes());
            rows.extend([0; 4]);
            rows.extend(start.0.to_be_bytes());
            rows.extend(norm.to_be_bytes());
            rows.extend(factor.to_be_bytes());
            rows.extend(raw_offset.to_be_bytes());
            rows.extend(count.to_be_bytes());
            rows.extend([0; 4]);
            rows.extend(((pos - offsets[4]) as u64).to_be_bytes());
            rows.extend(width.to_be_bytes());
            rows.extend([0; 4]);
        }
        if rotation.is_some() {
            builder.finish_metric(nav, spec.coarse_ip())?;
            if spec.fde.as_ref().is_some_and(|f| f.revision == 2)
                && n >= 512
                && spec.index_dim >= 256
                && spec.bits == 4
            {
                super::super::micro::append(
                    nav,
                    offsets[2],
                    n as usize,
                    spec.index_dim as usize,
                    &rows[offsets[0]..],
                    &codes[offsets[1]..],
                )?;
            }
        }
        params.extend(&spec.canonical()[28..]);
        meta.extend(&spec.canonical()[..20]);
        meta.extend(n.to_be_bytes());
        meta.extend(spec.rotation_seed.to_be_bytes());
        meta.extend(spec.digest());
        for (b, offset) in blobs.iter().zip(offsets) {
            meta.extend((offset as u64).to_be_bytes());
            meta.extend(((b.len() - offset) as u64).to_be_bytes());
        }
        meta.extend([0; 32]);
    }
    Ok(std::iter::once(meta)
        .chain(blobs)
        .enumerate()
        .map(|(i, bytes)| ExtensionBlock {
            kind: FIRST + i as u32,
            count: if i == 0 || i == 6 {
                fields.len()
            } else {
                total
            },
            bytes: bytes.into(),
        })
        .collect())
}
