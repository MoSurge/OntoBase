//! Dense, segment-local vector fields. All scored row IDs belong to the
//! selected predicate and model. Intersect section 2, authorization, valid
//! time and L0 field versions when constructing the eligible-row bitmap.
//!
//! The metadata directory (`0x100`) is sorted by (predicate, model). Each
//! 32-byte descriptor contains the 4-byte predicate, model and dimension, four
//! bytes for dense kind/bit width/L2 metric/encoding revision, the row count,
//! a 64-bit rotation seed and a 32-bit flag indicating unique node ordinals.
//! All multibyte words are BE.
//! In descriptor order, the four following sections concatenate cache-line
//! aligned fields: 32-byte identity/factor records (`0x101`), packed bit
//! planes in increasing significance (`0x102`), sixteen 4-byte navigation
//! neighbors per row (`0x103`), and unpadded original f32 coordinates (`0x104`).
//! Revision 2 appends two levels of coarse centroids, posting offsets and row
//! IDs after each adjacency array to route filtered queries to nearby entries.
//! The seed defines the signs of the orthogonal Walsh–Hadamard transform;
//! vectors are zero-padded to the next power of two (at least eight).
#[cfg(test)]
mod audit;
#[cfg(test)]
mod compatibility;
mod kernels;
mod micro;
mod navigation;
mod quant;
mod routing;
mod search;
#[cfg(test)]
mod tests;
pub mod v3;
pub use search::{SearchBudget, SearchResult, SearchRoute};

use crate::{
    ExtensionBlock as Block,
    SegmentError::{Invalid, TooLarge},
    SegmentReader, SegmentResult,
    format::fixed,
};
use ontobase_traits::{Bytes, LocalOrdinal, PredId, TimestampNs, VectorMetric};
use std::collections::BTreeMap;

const META: usize = 32;
const ROW: usize = 32;
const DEGREE: usize = 16;
const ROTATION_SEED: u64 = 0xbdf0_b9ee_2b13_014d;

/// Score an L0 field with the same four-lane f64 reduction as mapped OSEG
/// vectors, so changing the storage tier leaves distances and ties stable.
pub fn squared_l2(left: &[f32], right: &[f32]) -> SegmentResult<f64> {
    if left.len() != right.len() || left.is_empty() || left.len() > 65536 {
        return Err(Invalid("vector dimension mismatch"));
    }
    let (groups, a) = left.as_chunks::<4>();
    let (other, b) = right.as_chunks::<4>();
    let mut sums = [0.0; 4];
    for (lhs, rhs) in groups.iter().zip(other) {
        for ((sum, &x), &y) in sums.iter_mut().zip(lhs).zip(rhs) {
            let delta = f64::from(x) - f64::from(y);
            *sum += delta * delta;
        }
    }
    let tail = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| {
            let delta = f64::from(x) - f64::from(y);
            delta * delta
        })
        .sum::<f64>();
    let total = sums.into_iter().sum::<f64>() + tail;
    if !total.is_finite() {
        return Err(Invalid("nonfinite vector"));
    }
    Ok(total)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VectorSpec {
    pub predicate: PredId,
    pub model_id: u32,
    pub dim: u32,
    pub bit_width: u8,
    pub metric: VectorMetric,
}

impl VectorSpec {
    fn check(self) -> SegmentResult<()> {
        if !(1..=65536).contains(&self.dim) || !(1..=4).contains(&self.bit_width) {
            return Err(Invalid("vector dimension or bit width"));
        }
        Ok(())
    }
    fn seed(self) -> u64 {
        ROTATION_SEED ^ (u64::from(self.predicate.get()) << 32 | u64::from(self.model_id))
    }
    fn code_size(self) -> usize {
        ((self.dim as usize).next_power_of_two().max(8) / 8) * usize::from(self.bit_width)
    }
}

pub struct VectorRow<'a> {
    pub ordinal: LocalOrdinal,
    pub valid_start: TimestampNs,
    pub values: &'a [f32],
}

pub struct VectorField<'a> {
    pub spec: VectorSpec,
    pub rows: Vec<VectorRow<'a>>,
}

/// Each field starts on a cache line in each of the four data sections.
pub fn encode_fields(node_count: u32, fields: &[VectorField<'_>]) -> SegmentResult<Vec<Block>> {
    if fields.is_empty() {
        return Ok(Vec::new());
    }
    let mut sections: [Vec<u8>; 5] = Default::default();
    let mut ordered: Vec<_> = fields.iter().collect();
    ordered.sort_unstable_by_key(|f| (f.spec.predicate, f.spec.model_id));
    if ordered.windows(2).any(|p| {
        (p[0].spec.predicate, p[0].spec.model_id) == (p[1].spec.predicate, p[1].spec.model_id)
    }) {
        return Err(Invalid("duplicate vector field"));
    }
    let mut total = 0usize;
    for field in ordered {
        let spec = field.spec;
        spec.check()?;
        let count = u32::try_from(field.rows.len()).map_err(|_| TooLarge)?;
        total = total.checked_add(count as usize).ok_or(TooLarge)?;
        let mut sorted: Vec<_> = field.rows.iter().collect();
        sorted.sort_unstable_by_key(|r| (r.ordinal.0, r.valid_start.0));
        let unique_ordinals = sorted
            .windows(2)
            .all(|pair| pair[0].ordinal != pair[1].ordinal);
        let mut prior = None;
        let rotation = quant::Rotation::new(spec.dim as usize, spec.seed());
        let mut rotated = Vec::new();
        let mut scratch = Vec::new();
        let mut builder = navigation::Builder::new(sorted.len());
        let [meta, rows, codes, nav, raw] = &mut sections;
        for section in [&mut *rows, &mut *codes, &mut *nav, &mut *raw] {
            section.resize(section.len().next_multiple_of(64), 0);
        }
        meta.extend(spec.predicate.to_be_bytes());
        meta.extend(spec.model_id.to_be_bytes());
        meta.extend(spec.dim.to_be_bytes());
        // Dense kind, bit width, squared-L2 metric, encoding revision.
        meta.extend([1, spec.bit_width, 1, 2]);
        meta.extend(count.to_be_bytes());
        meta.extend(spec.seed().to_be_bytes());
        meta.extend(u32::from(unique_ordinals).to_be_bytes());
        for row in sorted {
            let key = (row.ordinal.0, row.valid_start.0);
            if row.ordinal.0 >= node_count
                || Some(key) == prior
                || row.values.len() != spec.dim as usize
                || row.values.iter().any(|v| !v.is_finite())
            {
                return Err(Invalid("vector row identity or value"));
            }
            prior = Some(key);
            rotation.apply(row.values, &mut rotated);
            builder.push(&rotated);
            let (norm, factor) = quant::encode(&rotated, spec.bit_width, codes, &mut scratch);
            rows.extend(row.ordinal.0.to_be_bytes());
            rows.extend([0; 4]);
            rows.extend(row.valid_start.0.to_be_bytes());
            rows.extend(norm.to_be_bytes());
            rows.extend(factor.to_be_bytes());
            raw.extend(row.values.iter().flat_map(|v| v.to_be_bytes()));
        }
        builder.finish(nav)?;
    }
    Ok(sections
        .into_iter()
        .enumerate()
        .map(|(i, bytes)| Block {
            kind: Block::VECTOR_META + i as u32,
            count: if i == 0 { fields.len() } else { total },
            bytes: bytes.into(),
        })
        .collect())
}

pub struct DenseField {
    pub spec: VectorSpec,
    rows: Bytes,
    codes: Bytes,
    nav: Bytes,
    routing: Option<routing::Routing>,
    raw: Bytes,
    node_count: u32,
    unique_ordinals: bool,
    row_width: usize,
    inner_product: bool,
}

impl DenseField {
    pub fn rows(&self) -> usize {
        self.rows.len() / self.row_width
    }
    fn record(&self, row: u32) -> SegmentResult<&[u8]> {
        let start = (row as usize).checked_mul(self.row_width).ok_or(TooLarge)?;
        self.rows
            .get(start..start.checked_add(self.row_width).ok_or(TooLarge)?)
            .ok_or(Invalid("vector row index"))
    }
    pub fn identity(&self, row: u32) -> SegmentResult<(LocalOrdinal, TimestampNs)> {
        let bytes = self.record(row)?;
        Ok((
            LocalOrdinal(u32::from_be_bytes(fixed(bytes, 0)?)),
            TimestampNs(i64::from_be_bytes(fixed(bytes, 8)?)),
        ))
    }
    fn raw_row(&self, row: u32) -> SegmentResult<&[u8]> {
        if row as usize >= self.rows() {
            return Err(Invalid("vector row index"));
        }
        let width = self.spec.dim as usize * 4;
        let pos = row as usize * width;
        Ok(&self.raw[pos..pos + width])
    }
    pub fn values(&self, row: u32) -> SegmentResult<Vec<f32>> {
        Ok(self
            .raw_row(row)?
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&v| f32::from_be_bytes(v))
            .collect())
    }
    fn code(&self, row: u32) -> &[u8] {
        #[cfg(test)]
        audit::code();
        let width = self.spec.code_size();
        let pos = row as usize * width;
        &self.codes[pos..pos + width]
    }
    fn neighbors(&self, row: u32) -> impl Iterator<Item = u32> + '_ {
        let pos = row as usize * DEGREE * 4;
        self.nav[pos..pos + DEGREE * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&v| navigation::target(v))
    }
    fn valid_neighbors(&self, row: u32) -> bool {
        let mut unique = [row; DEGREE];
        let mut count = 0;
        for id in self.neighbors(row) {
            if id as usize >= self.rows() {
                return false;
            }
            if self.routing.is_some() && id != row {
                if unique[..count].contains(&id) {
                    return false;
                }
                unique[count] = id;
                count += 1;
            }
        }
        // Revision 2 uses the source row only to pad tiny fields. Older
        // adjacency arrays permit repeated links even on larger fields.
        self.routing.is_none() || count == DEGREE.min(self.rows() - 1)
    }
}

pub struct VectorIndex {
    fields: BTreeMap<(PredId, u32), DenseField>,
}

impl VectorIndex {
    pub fn open(reader: &SegmentReader<'_>) -> SegmentResult<Option<Self>> {
        let Some(meta) = reader.extension(Block::VECTOR_META) else {
            return Ok(None);
        };
        let section = |kind| {
            reader
                .extension(kind)
                .ok_or(Invalid("missing vector section"))
        };
        Self::decode(
            reader.header().node_count,
            meta,
            [
                section(Block::VECTOR_ROWS)?,
                section(Block::VECTOR_CODES)?,
                section(Block::VECTOR_NAVIGATION)?,
                section(Block::VECTOR_F32)?,
            ],
        )
        .map(Some)
    }
    fn decode(node_count: u32, meta: Block, blocks: [Block; 4]) -> SegmentResult<Self> {
        if meta.count.checked_mul(META) != Some(meta.bytes.len()) || meta.count == 0 {
            return Err(Invalid("vector field directory length"));
        }
        let counts = blocks.each_ref().map(|b| b.count);
        let mut data = blocks.map(|b| b.bytes);
        let mut consumed = [0usize; 4];
        let mut total = 0usize;
        let mut fields = BTreeMap::new();
        let mut previous = None;
        for bytes in meta.bytes.as_chunks::<META>().0 {
            let spec = VectorSpec {
                predicate: PredId::from_be_bytes(fixed(bytes, 0)?),
                model_id: u32::from_be_bytes(fixed(bytes, 4)?),
                dim: u32::from_be_bytes(fixed(bytes, 8)?),
                bit_width: bytes[13],
                metric: VectorMetric::SquaredL2,
            };
            spec.check()?;
            let key = (spec.predicate, spec.model_id);
            let flags = u32::from_be_bytes(fixed(bytes, 28)?);
            if bytes[12] != 1
                || bytes[14] != 1
                || !matches!(bytes[15], 1 | 2)
                || u64::from_be_bytes(fixed(bytes, 20)?) != spec.seed()
                || flags > 1
                || previous.is_some_and(|p| p >= key)
            {
                return Err(Invalid("vector field descriptor"));
            }
            previous = Some(key);
            let n = u32::from_be_bytes(fixed(bytes, 16)?) as usize;
            total = total.checked_add(n).ok_or(TooLarge)?;
            let mut parts: [Bytes; 4] = Default::default();
            for (i, width) in [ROW, spec.code_size(), DEGREE * 4, spec.dim as usize * 4]
                .into_iter()
                .enumerate()
            {
                let pad = (64 - consumed[i] % 64) % 64;
                let size = n.checked_mul(width).ok_or(TooLarge)?;
                let end = pad.checked_add(size).ok_or(TooLarge)?;
                if end > data[i].len() || data[i][..pad].iter().any(|&v| v != 0) {
                    return Err(Invalid("vector payload length or padding"));
                }
                parts[i] = data[i].split_to(end).slice(pad..);
                consumed[i] = consumed[i].checked_add(end).ok_or(TooLarge)?;
            }
            let [rows, codes, nav, raw] = parts;
            let routing = if bytes[15] == 2 && n > 0 {
                let size = routing::Routing::encoded_size(n)?;
                if data[2].len() < size {
                    return Err(Invalid("truncated navigation directory"));
                }
                consumed[2] = consumed[2].checked_add(size).ok_or(TooLarge)?;
                Some(routing::Routing::open(n, data[2].split_to(size))?)
            } else {
                None
            };
            fields.insert(
                key,
                DenseField {
                    spec,
                    rows,
                    codes,
                    nav,
                    routing,
                    raw,
                    node_count,
                    unique_ordinals: flags == 1,
                    row_width: ROW,
                    inner_product: false,
                },
            );
        }
        if data.iter().any(|b| !b.is_empty()) || counts.iter().any(|&c| c != total) {
            return Err(Invalid("vector trailing bytes or count"));
        }
        Ok(Self { fields })
    }
    pub fn field(&self, predicate: PredId, model_id: u32) -> Option<&DenseField> {
        self.fields.get(&(predicate, model_id))
    }
    pub fn fields(&self) -> impl Iterator<Item = &DenseField> {
        self.fields.values()
    }
    pub fn validate(&self) -> SegmentResult<()> {
        for f in self.fields() {
            if let Some(tree) = &f.routing {
                tree.validate()?;
            }
            let mut prior = None;
            let mut unique = true;
            for row in 0..f.rows() as u32 {
                let (ordinal, time) = f.identity(row)?;
                let key = (ordinal.0, time.0);
                if prior.is_some_and(|(o, _)| o == ordinal.0) {
                    unique = false;
                }
                let rec = f.record(row)?;
                if ordinal.0 >= f.node_count
                    || prior.is_some_and(|p| p >= key)
                    || rec[4..8] != [0; 4]
                    || [
                        f64::from_be_bytes(fixed(rec, 16)?),
                        f64::from_be_bytes(fixed(rec, 24)?),
                    ]
                    .into_iter()
                    .any(|value| !value.is_finite() || value < 0.0)
                    || !f.valid_neighbors(row)
                    || f.raw_row(row)?
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|&v| !f32::from_be_bytes(v).is_finite())
                {
                    return Err(Invalid("vector row or navigation payload"));
                }
                prior = Some(key);
            }
            if unique != f.unique_ordinals {
                return Err(Invalid("vector ordinal cardinality flag"));
            }
        }
        Ok(())
    }
}
