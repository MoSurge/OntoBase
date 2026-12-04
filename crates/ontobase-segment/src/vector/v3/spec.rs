use super::*;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct SlotMetadata {
    pub predicate: PredId,
    pub model_id: u32,
    pub format: FieldFormat,
    pub index_dim: u32,
}

/// The public metadata can be borrowed but cannot be mutated independently
/// of the validated definition bytes, transform matrices and content digest.
#[derive(Clone, Debug)]
pub struct SlotSpec {
    metadata: SlotMetadata,
    pub(super) raw_dim: u32,
    pub(super) bits: u8,
    pub(super) metric: VectorMetric,
    pub(super) rotation_seed: u64,
    pub(super) fde: Option<Fde>,
    canonical: Bytes,
    hash: [u8; 32],
}

impl std::ops::Deref for SlotSpec {
    type Target = SlotMetadata;
    fn deref(&self) -> &SlotMetadata {
        &self.metadata
    }
}

#[derive(Clone, Debug)]
pub(super) struct Fde {
    pub repeats: usize,
    pub hash_bits: usize,
    pub projection: usize,
    pub matrix: Arc<[f32]>,
}
impl SlotSpec {
    /// Dense prefixes are accepted only when the caller supplies the catalog-approved prefix.
    pub fn new(
        predicate: PredId,
        model_id: u32,
        format: FieldFormat,
        prefix: Option<u32>,
    ) -> SegmentResult<Self> {
        let (raw, index, bits, metric, tag, flags) = match format {
            FieldFormat::Dense {
                dim,
                bit_width,
                metric,
            } => (
                dim,
                prefix.unwrap_or(dim),
                bit_width,
                metric,
                1,
                u8::from(prefix.is_some()),
            ),
            FieldFormat::Matryoshka {
                dim,
                prefix_dim,
                bit_width,
                metric,
            } if prefix.is_none_or(|p| p == prefix_dim) => {
                (dim, prefix_dim, bit_width, metric, 1, 1)
            }
            FieldFormat::MultiVector { token_dim, metric } if prefix.is_none() => {
                (token_dim, 4096, 4, metric, 3, 0)
            }
            FieldFormat::Binary { bits, metric } if prefix.is_none() => {
                (bits, bits, 0, metric, 4, 0)
            }
            _ => return Err(Invalid("unsupported slot specification")),
        };
        let mut definition = Vec::new();
        definition.extend(predicate.to_be_bytes());
        definition.extend(model_id.to_be_bytes());
        definition.extend([tag, metric_tag(metric)?, bits, flags]);
        definition.extend(raw.to_be_bytes());
        definition.extend(index.to_be_bytes());
        let rotation = if tag == 4 {
            0
        } else {
            super::super::ROTATION_SEED ^ (u64::from(predicate.get()) << 32 | u64::from(model_id))
        };
        definition.extend(rotation.to_be_bytes());
        if tag == 3 {
            if raw == 0 || raw > 65536 {
                return Err(Invalid("multi-vector dimension"));
            }
            let (r, h, p) = (16_u32, 4_u32, 16_u32);
            for v in [r, h, p, 1] {
                definition.extend(v.to_be_bytes());
            }
            let seed = 42_u64;
            definition.extend(seed.to_be_bytes());
            definition.resize(28 + 64, 0);
            let mut rng = blake3::Hasher::new();
            rng.update(b"OntoBase/MUVERA/SIMHASH/v1");
            rng.update(&seed.to_be_bytes());
            let mut stream = rng.finalize_xof();
            let mut pair = [0u8; 16];
            for _ in 0..r * h * raw {
                stream.fill(&mut pair);
                let uniform = |b: u64| ((b >> 12) as f64 + 0.5) / (1u64 << 52) as f64;
                let a = uniform(u64::from_be_bytes(fixed(&pair, 0)?));
                let b = uniform(u64::from_be_bytes(fixed(&pair, 8)?));
                let x = ((-2.0 * a.ln()).sqrt() * (std::f64::consts::TAU * b).cos()) as f32;
                definition.extend(x.to_be_bytes());
            }
            let scale = 1.0 / (p as f32).sqrt();
            for _ in 0..r * p * raw {
                let mut b = [0];
                stream.fill(&mut b);
                definition.extend((if b[0] & 1 == 0 { scale } else { -scale }).to_be_bytes());
            }
        }
        Self::from_definition(&definition)
    }
    pub fn canonical_definition(&self) -> Vec<u8> {
        self.canonical.to_vec()
    }
    pub fn digest(&self) -> [u8; 32] {
        self.hash
    }
    pub fn raw_dim(&self) -> u32 {
        self.raw_dim
    }
    pub fn from_definition(bytes: &[u8]) -> SegmentResult<Self> {
        if bytes.len() < 28 {
            return Err(Invalid("short slot definition"));
        }
        let predicate = PredId::from_be_bytes(fixed(bytes, 0)?);
        let model_id = u32be(bytes, 4)?;
        let tag = bytes[8];
        let metric = decode_metric(bytes[9])?;
        let bits = bytes[10];
        let flags = bytes[11];
        let raw_dim = u32be(bytes, 12)?;
        let index_dim = u32be(bytes, 16)?;
        let rotation_seed = u64be(bytes, 20)?;
        if !(1..=65536).contains(&raw_dim) || !(1..=65536).contains(&index_dim) {
            return Err(Invalid("invalid slot dimensions"));
        }
        let dense_metric = matches!(
            metric,
            VectorMetric::InnerProduct | VectorMetric::SquaredL2 | VectorMetric::Cosine
        );
        let format = match (tag, flags) {
            (1, 0) if dense_metric && index_dim == raw_dim => FieldFormat::Dense {
                dim: raw_dim,
                bit_width: bits,
                metric,
            },
            (1, 1) if dense_metric && index_dim <= raw_dim => FieldFormat::Matryoshka {
                dim: raw_dim,
                prefix_dim: index_dim,
                bit_width: bits,
                metric,
            },
            (3, 0) if matches!(metric, VectorMetric::Cosine | VectorMetric::InnerProduct) => {
                FieldFormat::MultiVector {
                    token_dim: raw_dim,
                    metric,
                }
            }
            (4, 0)
                if matches!(metric, VectorMetric::Hamming | VectorMetric::Tanimoto)
                    && bits == 0
                    && raw_dim == index_dim
                    && rotation_seed == 0 =>
            {
                FieldFormat::Binary {
                    bits: raw_dim,
                    metric,
                }
            }
            _ => return Err(Invalid("invalid vector definition")),
        };
        if tag != 4 && !(1..=9).contains(&bits) {
            return Err(Invalid("RaBitQ bit width"));
        }
        let params = &bytes[28..];
        let fde = if tag == 3 {
            let r = u32be(params, 0)? as usize;
            let h = u32be(params, 4)? as usize;
            let p = u32be(params, 8)? as usize;
            if u32be(params, 12)? != 1
                || params.get(24..64) != Some(&[0; 40])
                || r == 0
                || h > 16
                || p == 0
                || r.checked_mul(1 << h).and_then(|n| n.checked_mul(p)) != Some(index_dim as usize)
            {
                return Err(Invalid("invalid FDE parameters"));
            }
            let n = r
                .checked_mul(h + p)
                .and_then(|n| n.checked_mul(raw_dim as usize))
                .ok_or(TooLarge)?;
            if n > 32 * 1024 * 1024
                || n.checked_mul(4).and_then(|n| n.checked_add(64)) != Some(params.len())
            {
                return Err(Invalid("invalid FDE matrix length"));
            }
            let matrix = params[64..]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|v| f32::from_be_bytes(*v))
                .collect::<Vec<_>>();
            if matrix.iter().any(|v| !v.is_finite()) {
                return Err(Invalid("nonfinite projection matrix"));
            }
            Some(Fde {
                repeats: r,
                hash_bits: h,
                projection: p,
                matrix: matrix.into(),
            })
        } else {
            if !params.is_empty() {
                return Err(Invalid("unexpected slot parameters"));
            }
            None
        };
        Ok(Self {
            metadata: SlotMetadata {
                predicate,
                model_id,
                format,
                index_dim,
            },
            raw_dim,
            bits,
            metric,
            rotation_seed,
            fde,
            canonical: Bytes::copy_from_slice(bytes),
            hash: *blake3::hash(bytes).as_bytes(),
        })
    }
    /// Conservative component-work charge for preparing a query or encoding a hot row.
    /// Includes the signed Hadamard transform and the larger of the query LUT
    /// construction and the document's iterative RaBitQ fit and plane packing.
    pub fn encoding_work(&self, items: usize) -> SegmentResult<usize> {
        let raw = self.raw_dim as usize;
        if (self.fde.is_none() && items != 1) || items == 0 || items > 4096 {
            return Err(Invalid("invalid item count for encoding budget"));
        }
        if self.bits == 0 {
            return Ok(raw.div_ceil(64));
        }
        let padded = (self.index_dim as usize).next_power_of_two().max(8);
        let transform =
            padded.saturating_mul(40 + padded.ilog2() as usize + usize::from(self.bits));
        let input = raw.saturating_mul(items);
        if let Some(f) = &self.fde {
            let buckets = 1usize << f.hash_bits;
            // Hash every token, aggregate its coordinates, fill empty buckets
            // by Hamming distance and project every bucket on all p axes.
            let rep = input
                .saturating_mul(f.hash_bits + 2)
                .saturating_add(buckets.saturating_mul(items))
                .saturating_add(buckets.saturating_mul(raw).saturating_mul(f.projection + 1));
            Ok(transform
                .saturating_add(input)
                .saturating_add(f.repeats.saturating_mul(rep)))
        } else {
            Ok(transform.saturating_add(input.saturating_mul(2)))
        }
    }
    pub fn validate_query(&self, value: &FieldValue) -> SegmentResult<()> {
        super::score::check(self.format, value)
    }
    pub fn validate_field(&self, field: &FieldChange) -> SegmentResult<()> {
        if field.format != self.format
            || field.model_id != self.model_id
            || field.fact.predicate != self.predicate
        {
            return Err(Invalid("slot and witness disagree"));
        }
        if let Some(value) = &field.value {
            self.validate_query(value)?;
        }
        Ok(())
    }
    pub(super) fn canonical(&self) -> &[u8] {
        &self.canonical
    }
    pub(super) fn coarse_ip(&self) -> bool {
        self.metric != VectorMetric::SquaredL2
    }
}
fn metric_tag(metric: VectorMetric) -> SegmentResult<u8> {
    Ok(match metric {
        VectorMetric::SquaredL2 => 1,
        VectorMetric::Cosine => 2,
        VectorMetric::InnerProduct => 3,
        VectorMetric::Hamming => 4,
        VectorMetric::Tanimoto => 5,
        _ => return Err(Invalid("unsupported slot metric")),
    })
}
fn decode_metric(tag: u8) -> SegmentResult<VectorMetric> {
    Ok(match tag {
        1 => VectorMetric::SquaredL2,
        2 => VectorMetric::Cosine,
        3 => VectorMetric::InnerProduct,
        4 => VectorMetric::Hamming,
        5 => VectorMetric::Tanimoto,
        _ => return Err(Invalid("unknown stored metric")),
    })
}
