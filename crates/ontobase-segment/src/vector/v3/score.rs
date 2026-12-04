use super::*;

pub(super) fn check(format: FieldFormat, value: &FieldValue) -> SegmentResult<()> {
    let check_vector = |v: &[f32], d: u32, prefix: u32, metric: VectorMetric| {
        if v.len() != d as usize || v.iter().any(|x| !x.is_finite()) {
            return Err(Invalid("vector shape or nonfinite coordinate"));
        }
        if metric == VectorMetric::Cosine
            && !v
                .get(..prefix as usize)
                .is_some_and(|v| v.iter().any(|&x| x != 0.))
        {
            return Err(Invalid("zero cosine norm"));
        }
        Ok(())
    };
    match (format, value) {
        (FieldFormat::Dense { dim, metric, .. }, FieldValue::Dense(v)) => {
            check_vector(v, dim, dim, metric)
        }
        (
            FieldFormat::Matryoshka {
                dim,
                prefix_dim,
                metric,
                ..
            },
            FieldValue::Dense(v),
        ) => check_vector(v, dim, prefix_dim, metric),
        (FieldFormat::MultiVector { token_dim, metric }, FieldValue::MultiVector(tokens)) => {
            if tokens.is_empty()
                || tokens.len() > 4096
                || tokens.len().saturating_mul(token_dim as usize) > 8 * 1024 * 1024
            {
                return Err(Invalid("token set cardinality or size"));
            }
            tokens
                .iter()
                .try_for_each(|v| check_vector(v, token_dim, token_dim, metric))
        }
        (FieldFormat::Binary { bits, .. }, FieldValue::Binary(bytes))
            if bits > 0 && bytes.len() == (bits as usize).div_ceil(64) * 8 =>
        {
            let rem = bits % 64;
            if rem != 0 && u64be(bytes, bytes.len() - 8)? >> rem != 0 {
                return Err(Invalid("binary high padding bits"));
            }
            Ok(())
        }
        _ => Err(Invalid("value and slot format mismatch")),
    }
}
fn norm(v: &[f32]) -> f64 {
    v.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>().sqrt()
}
fn native(a: &[f32], b: &[f32], metric: VectorMetric) -> f64 {
    // L2 uses the shared four-lane reduction in exact_score_for.
    let dot = dot_f32(a, b);
    if metric == VectorMetric::Cosine {
        dot / (norm(a) * norm(b))
    } else {
        dot
    }
}
fn dot_f32(a: &[f32], b: &[f32]) -> f64 {
    let mut lanes = [0.; 4];
    let (ba, ta) = a.as_chunks::<4>();
    let (bb, tb) = b.as_chunks::<4>();
    for (x, y) in ba.iter().zip(bb) {
        for i in 0..4 {
            lanes[i] += f64::from(x[i]) * f64::from(y[i]);
        }
    }
    lanes.into_iter().sum::<f64>()
        + ta.iter()
            .zip(tb)
            .map(|(&x, &y)| f64::from(x) * f64::from(y))
            .sum::<f64>()
}
fn binary_score(a: &[u8], b: &[u8], metric: VectorMetric) -> f64 {
    let mut count = 0u32;
    let mut union = 0u32;
    for (&x, &y) in a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0) {
        let (x, y) = (u64::from_be_bytes(x), u64::from_be_bytes(y));
        if metric == VectorMetric::Hamming {
            count += (x ^ y).count_ones();
        } else {
            count += (x & y).count_ones();
            union += (x | y).count_ones();
        }
    }
    if metric == VectorMetric::Hamming {
        f64::from(count)
    } else if union == 0 {
        1.
    } else {
        f64::from(count) / f64::from(union)
    }
}
pub fn component_work(
    format: FieldFormat,
    query: &FieldValue,
    document_items: u32,
) -> SegmentResult<usize> {
    let (dim, n) = match (format, query) {
        (
            FieldFormat::Dense { dim, .. } | FieldFormat::Matryoshka { dim, .. },
            FieldValue::Dense(_),
        ) => (dim, 1),
        (FieldFormat::MultiVector { token_dim, .. }, FieldValue::MultiVector(q)) => {
            (token_dim, q.len())
        }
        (FieldFormat::Binary { bits, .. }, FieldValue::Binary(_)) => (bits.div_ceil(64), 1),
        _ => return Err(Invalid("vector work shape")),
    };
    (dim as usize)
        .checked_mul(n)
        .and_then(|v| v.checked_mul(document_items as usize))
        .ok_or(TooLarge)
}
pub fn exact_score(spec: &SlotSpec, query: &FieldValue, value: &FieldValue) -> SegmentResult<f64> {
    exact_score_for(spec.format, query, value)
}
pub fn exact_score_for(
    format: FieldFormat,
    query: &FieldValue,
    value: &FieldValue,
) -> SegmentResult<f64> {
    validate_query(format, query)?;
    check(format, value)?;
    match (format, query, value) {
        (
            FieldFormat::Dense {
                metric: VectorMetric::SquaredL2,
                ..
            }
            | FieldFormat::Matryoshka {
                metric: VectorMetric::SquaredL2,
                ..
            },
            FieldValue::Dense(q),
            FieldValue::Dense(d),
        ) => super::super::squared_l2(q, d),
        (
            FieldFormat::Dense { metric, .. } | FieldFormat::Matryoshka { metric, .. },
            FieldValue::Dense(q),
            FieldValue::Dense(d),
        ) => Ok(native(q, d, metric)),
        (
            FieldFormat::MultiVector { metric, .. },
            FieldValue::MultiVector(q),
            FieldValue::MultiVector(d),
        ) => Ok(q
            .iter()
            .map(|q| {
                d.iter()
                    .map(|d| native(q, d, metric))
                    .fold(f64::NEG_INFINITY, f64::max)
            })
            .sum()),
        (FieldFormat::Binary { metric, .. }, FieldValue::Binary(q), FieldValue::Binary(d)) => {
            Ok(binary_score(q, d, metric))
        }
        _ => Err(Invalid("incompatible score operands")),
    }
}
pub(super) fn mapped_score(spec: &SlotSpec, q: &FieldValue, data: &[u8]) -> SegmentResult<f64> {
    let metric = spec.metric;
    let score = match q {
        FieldValue::Dense(v) if metric == VectorMetric::SquaredL2 => {
            super::super::kernels::l2(data, v)
        }
        FieldValue::Dense(v) => mapped_dot(v, data, metric),
        FieldValue::MultiVector(tokens) => {
            let width = spec.raw_dim as usize * 4;
            tokens
                .iter()
                .map(|q| {
                    data.chunks_exact(width)
                        .map(|row| mapped_dot(q, row, metric))
                        .fold(f64::NEG_INFINITY, f64::max)
                })
                .sum()
        }
        FieldValue::Binary(v) => binary_score(v, data, metric),
        _ => return Err(Invalid("unsupported score operand")),
    };
    if !score.is_finite() {
        return Err(Invalid("nonfinite exact score"));
    }
    Ok(score)
}
fn mapped_dot(q: &[f32], data: &[u8], metric: VectorMetric) -> f64 {
    let dot = super::super::kernels::dot_floats(data, q);
    if metric != VectorMetric::Cosine {
        return dot;
    }
    let n = data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|v| f64::from(f32::from_be_bytes(*v)).powi(2))
        .sum::<f64>()
        .sqrt();
    dot / (norm(q) * n)
}
impl SlotSpec {
    /// Construct the unquantized index vector for a caller-supplied field value.
    /// A query and document use different projections for occupied and empty MUVERA buckets.
    pub fn coarse(&self, value: &FieldValue, query: bool) -> SegmentResult<Vec<f32>> {
        self.validate_query(value)?;
        let out = match value {
            FieldValue::Dense(v) => {
                let mut prefix = v[..self.index_dim as usize].to_vec();
                if self.metric == VectorMetric::Cosine {
                    let n = norm(&prefix);
                    for v in &mut prefix {
                        *v = (f64::from(*v) / n) as f32;
                    }
                }
                prefix
            }
            FieldValue::MultiVector(tokens) => {
                let f = self
                    .fde
                    .as_ref()
                    .ok_or(Invalid("missing MUVERA parameters"))?;
                let d = self.raw_dim as usize;
                let bins = 1usize << f.hash_bits;
                let split = f.repeats * f.hash_bits * d;
                let (planes, proj) = f.matrix.split_at(split);
                let mut output = Vec::with_capacity(self.index_dim as usize);
                let inv: Vec<_> = tokens
                    .iter()
                    .map(|x| {
                        if self.metric == VectorMetric::Cosine {
                            1. / norm(x)
                        } else {
                            1.
                        }
                    })
                    .collect();
                // Materialize coordinates only for occupied buckets; sparse high-dimensional
                // profiles must fit within the original bounded token count.
                let mut sums = vec![0f64; bins.min(tokens.len()) * d];
                let mut positions = vec![0usize; bins];
                let mut empty_coords = vec![0.; d];
                let mut cached = vec![usize::MAX; tokens.len()];
                let mut sizes = vec![0usize; bins];
                let mut codes = vec![0usize; tokens.len()];
                for r in 0..f.repeats {
                    sums.fill(0.);
                    sizes.fill(0);
                    cached.fill(usize::MAX);
                    let mut used = 0usize;
                    for (i, t) in tokens.iter().enumerate() {
                        let mut key = 0;
                        for j in 0..f.hash_bits {
                            let off = (r * f.hash_bits + j) * d;
                            if dot_f32(t, &planes[off..off + d]) > 0. {
                                key |= 1 << j;
                            }
                        }
                        if sizes[key] == 0 {
                            positions[key] = used;
                            used += 1;
                        }
                        sizes[key] += 1;
                        codes[i] = key;
                        let offset = positions[key] * d;
                        for (dst, &x) in sums[offset..offset + d].iter_mut().zip(t.iter()) {
                            *dst += f64::from(x) * inv[i];
                        }
                    }
                    for (b, &size) in sizes.iter().enumerate() {
                        let coords = if size == 0 {
                            if query {
                                output.resize(output.len() + f.projection, 0.);
                                continue;
                            }
                            let i = codes
                                .iter()
                                .enumerate()
                                .min_by_key(|(_, code)| (**code ^ b).count_ones())
                                .map(|(i, _)| i)
                                .ok_or(Invalid("empty document"))?;
                            if cached[i] != usize::MAX {
                                output.extend_from_within(cached[i]..cached[i] + f.projection);
                                continue;
                            }
                            cached[i] = output.len();
                            for (dst, &x) in empty_coords.iter_mut().zip(tokens[i].iter()) {
                                *dst = f64::from(x) * inv[i];
                            }
                            &empty_coords[..]
                        } else {
                            let offset = positions[b] * d;
                            let coords = &mut sums[offset..offset + d];
                            if !query {
                                for x in &mut *coords {
                                    *x /= size as f64;
                                }
                            }
                            &coords[..]
                        };
                        let base = r * f.projection * d;
                        let matrix = &proj[base..base + f.projection * d];
                        if f.projection.is_multiple_of(4) {
                            for axes in matrix.chunks_exact(4 * d) {
                                let mut acc = [-0.0f64; 4];
                                for (&x, weights) in coords.iter().zip(axes.as_chunks::<4>().0) {
                                    for (dst, &w) in acc.iter_mut().zip(weights) {
                                        *dst += x * f64::from(w);
                                    }
                                }
                                output.extend(acc.map(|v| v as f32));
                            }
                        } else {
                            for axis in matrix.chunks_exact(d) {
                                output.push(
                                    coords
                                        .iter()
                                        .zip(axis)
                                        .map(|(&x, &w)| x * f64::from(w))
                                        .sum::<f64>() as f32,
                                );
                            }
                        }
                    }
                }
                output
            }
            _ => return Err(Invalid("unsupported coarse vector")),
        };
        if out.iter().any(|v| !v.is_finite()) {
            return Err(Invalid("nonfinite FDE"));
        }
        Ok(out)
    }
}
