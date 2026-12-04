use super::super::{DenseField, VectorSpec, routing};
use super::*;
use std::{ops::Range, sync::Arc};

pub struct SlotIndex {
    slots: BTreeMap<(PredId, u32, Modality), Slot>,
}
pub struct Slot {
    pub spec: SlotSpec,
    tenant: TenantId,
    rows: Bytes,
    raw: Bytes,
    witnesses: Bytes,
    pub(super) dense: Option<DenseField>,
    node_count: u32,
}
pub struct PreparedQuery<'q> {
    value: &'q FieldValue,
    format: FieldFormat,
}
fn range(bytes: &[u8], pos: usize, limit: usize) -> SegmentResult<Range<usize>> {
    let offset = usize::try_from(u64be(bytes, pos)?).map_err(|_| TooLarge)?;
    let len = usize::try_from(u64be(bytes, pos + 8)?).map_err(|_| TooLarge)?;
    let end = offset.checked_add(len).ok_or(TooLarge)?;
    if end > limit {
        return Err(Invalid("out-of-bounds slot slice"));
    }
    Ok(offset..end)
}
fn zero(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| b == 0)
}
impl SlotIndex {
    pub fn open(reader: &SegmentReader<'_>) -> SegmentResult<Option<Self>> {
        if reader.header().capabilities & 0x10 == 0 {
            return Ok(None);
        }
        let block = |i| {
            reader
                .extension(FIRST + i)
                .ok_or(Invalid("missing revision 3 section"))
        };
        let meta = block(0)?;
        if meta.count == 0
            || meta
                .count
                .checked_mul(DESC)
                .and_then(|n| n.checked_add(HEADER))
                != Some(meta.bytes.len())
            || meta.bytes[..8] != *b"VEC3\0\x03\0\xc0"
            || u32be(&meta.bytes, 8)? as usize != meta.count
            || !zero(&meta.bytes[12..HEADER])
        {
            return Err(Invalid("invalid revision 3 directory"));
        }
        let sections = [
            block(1)?,
            block(2)?,
            block(3)?,
            block(4)?,
            block(5)?,
            block(6)?,
        ];
        let mut ends = [0usize; 6];
        let mut slots = BTreeMap::new();
        let mut total = 0usize;
        for d in meta.bytes[HEADER..].as_chunks::<DESC>().0 {
            if !zero(&d[160..]) {
                return Err(Invalid("reserved descriptor bits"));
            }
            let mut parts: [Bytes; 6] = Default::default();
            for i in 0..6 {
                let b = &sections[i].bytes;
                let r = range(d, 64 + 16 * i, b.len())?;
                if r.start != aligned(ends[i])? || !zero(&b[ends[i]..r.start]) {
                    return Err(Invalid("noncanonical slot offset"));
                }
                ends[i] = r.end;
                parts[i] = b.slice(r);
            }
            let [rows, codes, nav, raw, witnesses, params] = parts;
            let def = [&d[..20], &d[24..32], &params].concat();
            let spec = SlotSpec::from_definition(&def)?;
            if d[32..64] != spec.digest() {
                return Err(Invalid("slot definition digest"));
            }
            let key = (spec.predicate, spec.model_id, spec.format.modality());
            if slots.last_key_value().is_some_and(|(old, _)| *old >= key) {
                return Err(Invalid("slot order or duplicate"));
            }
            let count = u32be(d, 20)? as usize;
            total = total.checked_add(count).ok_or(TooLarge)?;
            if count.checked_mul(ROW) != Some(rows.len()) {
                return Err(Invalid("row count"));
            }
            let node_count = reader.header().node_count;
            let dense = if spec.bits != 0 {
                let legacy = VectorSpec {
                    predicate: spec.predicate,
                    model_id: spec.model_id,
                    dim: spec.index_dim,
                    bit_width: spec.bits,
                    metric: ontobase_traits::VectorMetric::SquaredL2,
                };
                let adj = count
                    .checked_mul(super::super::DEGREE * 4)
                    .ok_or(TooLarge)?;
                if count.checked_mul(legacy.code_size()) != Some(codes.len()) || nav.len() < adj {
                    return Err(Invalid("vector code or navigation length"));
                }
                let routing = if count == 0 {
                    if !nav.is_empty() {
                        return Err(Invalid("nonempty routing for empty slot"));
                    }
                    None
                } else {
                    let end = adj
                        .checked_add(routing::Routing::encoded_size(count)?)
                        .ok_or(TooLarge)?;
                    if end > nav.len() {
                        return Err(Invalid("short navigation directory"));
                    }
                    let mut router = routing::Routing::open(count, nav.slice(adj..end))?;
                    if nav.len() > end {
                        if !spec.fde.as_ref().is_some_and(|f| f.revision == 2)
                            || spec.bits != 4
                            || spec.index_dim < 256
                        {
                            return Err(Invalid("unexpected navigation trailer"));
                        }
                        let start = aligned(end)?;
                        if !nav.get(end..start).is_some_and(zero) {
                            return Err(Invalid("navigation trailer alignment"));
                        }
                        router.micro = Some(super::super::micro::MicroRouter::open(
                            nav.slice(start..),
                            count,
                            spec.index_dim as usize,
                        )?);
                    }
                    Some(router)
                };
                Some(DenseField {
                    spec: legacy,
                    rows: rows.clone(),
                    codes,
                    nav: nav.slice(..adj),
                    routing,
                    raw: Bytes::new(),
                    node_count,
                    unique_ordinals: false,
                    row_width: ROW,
                    inner_product: spec.coarse_ip(),
                })
            } else {
                if !codes.is_empty() || !nav.is_empty() {
                    return Err(Invalid("binary navigation or codes"));
                }
                None
            };
            slots.insert(
                key,
                Slot {
                    spec,
                    tenant: reader.header().tenant,
                    rows,
                    raw,
                    witnesses,
                    dense,
                    node_count,
                },
            );
        }
        if sections.iter().enumerate().any(|(i, b)| {
            ends[i] != b.bytes.len() || b.count != if i == 5 { meta.count } else { total }
        }) {
            return Err(Invalid("trailing slot bytes or count"));
        }
        Ok(Some(Self { slots }))
    }
    pub fn fields(&self) -> impl Iterator<Item = &Slot> {
        self.slots.values()
    }
    pub fn field(&self, p: PredId, model: u32, modality: Modality) -> Option<&Slot> {
        self.slots.get(&(p, model, modality))
    }
    pub fn validate(&self, reader: &SegmentReader<'_>) -> SegmentResult<()> {
        for slot in self.fields() {
            slot.validate(reader)?;
        }
        Ok(())
    }
}
impl Slot {
    pub fn rows(&self) -> usize {
        self.rows.len() / ROW
    }
    pub fn coarse_bytes(&self) -> usize {
        self.dense
            .as_ref()
            .map_or(0, |f| f.codes.len() + 16 * self.rows())
    }
    pub fn raw_bytes(&self) -> usize {
        self.raw.len()
    }
    fn record(&self, row: u32) -> SegmentResult<&[u8]> {
        self.rows
            .as_chunks::<ROW>()
            .0
            .get(row as usize)
            .map(<[_; ROW]>::as_slice)
            .ok_or(Invalid("invalid row index"))
    }
    pub fn identity(&self, row: u32) -> SegmentResult<(LocalOrdinal, TimestampNs)> {
        let rec = self.record(row)?;
        Ok((
            LocalOrdinal(u32be(rec, 0)?),
            TimestampNs(i64::from_be_bytes(fixed(rec, 8)?)),
        ))
    }
    pub fn item_count(&self, row: u32) -> SegmentResult<u32> {
        u32be(self.record(row)?, 40)
    }
    fn raw_range(&self, row: u32) -> SegmentResult<Range<usize>> {
        let r = self.record(row)?;
        let count = u32be(r, 40)? as usize;
        let stride = match self.spec.format {
            FieldFormat::Binary { bits, .. } if count == 1 => (bits as usize).div_ceil(64) * 8,
            FieldFormat::Dense { .. } | FieldFormat::Matryoshka { .. } if count == 1 => {
                self.spec.raw_dim as usize * 4
            }
            FieldFormat::MultiVector { .. }
                if (1..=4096).contains(&count)
                    && count.saturating_mul(self.spec.raw_dim as usize) <= 8 * 1024 * 1024 =>
            {
                self.spec.raw_dim as usize * 4
            }
            _ => return Err(Invalid("invalid payload item count")),
        };
        let off = usize::try_from(u64be(r, 32)?).map_err(|_| TooLarge)?;
        let end = count
            .checked_mul(stride)
            .and_then(|n| n.checked_add(off))
            .ok_or(TooLarge)?;
        if end > self.raw.len() || !off.is_multiple_of(64) {
            return Err(Invalid("invalid raw offset"));
        }
        Ok(off..end)
    }
    fn witness_range(&self, row: u32) -> SegmentResult<Range<usize>> {
        let r = self.record(row)?;
        let start = usize::try_from(u64be(r, 48)?).map_err(|_| TooLarge)?;
        let end = start.checked_add(u32be(r, 56)? as usize).ok_or(TooLarge)?;
        if end > self.witnesses.len() {
            return Err(Invalid("invalid witness range"));
        }
        Ok(start..end)
    }
    pub fn witness(&self, row: u32) -> SegmentResult<FieldChange> {
        let data = &self.witnesses[self.witness_range(row)?];
        let mut c = witness::Cursor(data);
        let w = witness::read_fact(&mut c, self.tenant).map_err(physical)?;
        if w.kind != ChangeKind::Insert
            || w.fact.predicate != self.spec.predicate
            || c.0.len() != 38
            || u32be(c.0, 0)? != self.spec.model_id
            || c.0[4] != self.spec.format.modality().witness_tag()
            || c.0[5] != self.spec.metric.witness_tag()
            || c.0[6..] != self.spec.digest()
        {
            return Err(Invalid("invalid bound field witness"));
        }
        Ok(FieldChange {
            model_id: self.spec.model_id,
            format: self.spec.format,
            fact: w.fact,
            value: None,
        })
    }
    pub fn value(&self, row: u32) -> SegmentResult<FieldValue> {
        let data = &self.raw[self.raw_range(row)?];
        let floats = |d: &[u8]| -> Arc<[f32]> {
            d.as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_be_bytes(*b))
                .collect()
        };
        Ok(match self.spec.format {
            FieldFormat::Dense { .. } | FieldFormat::Matryoshka { .. } => {
                FieldValue::Dense(floats(data))
            }
            FieldFormat::MultiVector { .. } => FieldValue::MultiVector(
                data.chunks_exact(self.spec.raw_dim as usize * 4)
                    .map(floats)
                    .collect(),
            ),
            FieldFormat::Binary { .. } => FieldValue::Binary(Arc::from(data)),
            _ => return Err(Invalid("unrecognized row modality")),
        })
    }
    pub fn row(&self, row: u32) -> SegmentResult<FieldChange> {
        let mut f = self.witness(row)?;
        f.value = Some(self.value(row)?);
        Ok(f)
    }
    fn validate(&self, reader: &SegmentReader<'_>) -> SegmentResult<()> {
        let mut prev = None;
        let mut end = 0;
        let mut wend = 0;
        if let Some(tree) = self.dense.as_ref().and_then(|f| f.routing.as_ref()) {
            tree.validate()?;
        }
        for i in 0..self.rows() as u32 {
            let rec = self.record(i)?;
            let k = self.identity(i)?;
            let (n, f) = (
                f64::from_be_bytes(fixed(rec, 16)?),
                f64::from_be_bytes(fixed(rec, 24)?),
            );
            if !zero(&rec[4..8])
                || !zero(&rec[44..48])
                || !zero(&rec[60..64])
                || !n.is_finite()
                || !f.is_finite()
                || n < 0.
                || f < 0.
                || ((n == 0.) != (f == 0.))
                || (self.spec.bits == 0 && (n.to_bits() != 0 || f.to_bits() != 0))
                || prev.is_some_and(|p| p >= k)
                || k.0.0 >= self.node_count
                || self.dense.as_ref().is_some_and(|f| !f.valid_neighbors(i))
            {
                return Err(Invalid("invalid immutable row or neighbors"));
            }
            prev = Some(k);
            let rr = self.raw_range(i)?;
            let wr = self.witness_range(i)?;
            if aligned(end)? != rr.start || !zero(&self.raw[end..rr.start]) || wend != wr.start {
                return Err(Invalid("noncanonical row offsets"));
            }
            end = rr.end;
            wend = wr.end;
            let field = self.row(i)?;
            if field.fact.subject != reader.node(k.0)? || field.fact.valid.start() != k.1 {
                return Err(Invalid("witness subject or valid start"));
            }
            self.spec.validate_field(&field)?;
        }
        if end != self.raw.len() || wend != self.witnesses.len() {
            return Err(Invalid("unreferenced vector row bytes"));
        }
        Ok(())
    }
    pub fn prepare<'q>(&self, q: &'q FieldValue) -> SegmentResult<PreparedQuery<'q>> {
        self.spec.validate_query(q)?;
        Ok(PreparedQuery {
            value: q,
            format: self.spec.format,
        })
    }
    pub fn exact_prepared(&self, row: u32, q: &PreparedQuery<'_>) -> SegmentResult<f64> {
        if q.format != self.spec.format {
            return Err(Invalid("prepared query format mismatch"));
        }
        let raw = &self.raw[self.raw_range(row)?];
        #[cfg(test)]
        super::super::audit::raw();
        score::mapped_score(&self.spec, q.value, raw)
    }
    pub fn exact(&self, row: u32, q: &FieldValue) -> SegmentResult<f64> {
        self.exact_prepared(row, &self.prepare(q)?)
    }
}
