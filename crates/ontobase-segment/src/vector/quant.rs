//! Extended RaBitQ with a zero centroid and a seeded randomized Hadamard rotation.
//! The centered B-bit code y has odd components. The unbiased inner product
//! estimate is (x·x)/(Rx·y) × (Rq·y), where R is orthogonal. Query components
//! use a common 15-bit scale so bit-plane accumulation is exact in i64.
use super::kernels;

pub(super) struct Rotation {
    signs: Vec<f64>,
}

fn mix(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

impl Rotation {
    pub fn new(dim: usize, seed: u64) -> Self {
        let size = dim.next_power_of_two().max(8);
        let scale = 1.0 / (size as f64).sqrt();
        let signs = (0..size)
            .map(|i| {
                if mix(seed.wrapping_add(i as u64)) & 1 == 0 {
                    scale
                } else {
                    -scale
                }
            })
            .collect();
        Self { signs }
    }

    pub fn apply(&self, input: &[f32], scratch: &mut Vec<f64>) {
        scratch.clear();
        scratch.extend(
            input
                .iter()
                .zip(&self.signs)
                .map(|(&v, &s)| f64::from(v) * s),
        );
        scratch.resize(self.signs.len(), 0.0);
        let mut half = 1;
        while half < scratch.len() {
            for pair in scratch.chunks_exact_mut(half * 2) {
                let (a, b) = pair.split_at_mut(half);
                for (a, b) in a.iter_mut().zip(b) {
                    let x = *a;
                    *a = x + *b;
                    *b = x - *b;
                }
            }
            half *= 2;
        }
    }
}

/// Max-correlation quantizer on the centered uniform RaBitQ codebook.
/// Alternate optimal scaling for a fixed direction and nearest-grid assignment.
/// The Gaussian starting steps minimize the scalar uniform-quantizer MSE.
pub(super) fn encode(x: &[f64], bits: u8, out: &mut Vec<u8>, codes: &mut Vec<u16>) -> (f64, f64) {
    let norm = x.iter().map(|v| v * v).sum::<f64>();
    let limit = (1_i32 << bits) - 1;
    let mut step = [
        1.596, 0.996, 0.586, 0.335, 0.188, 0.104, 0.057, 0.031, 0.0165,
    ][usize::from(bits - 1)]
        * (norm / x.len() as f64).sqrt();
    codes.resize(x.len(), 0);
    let mut xy = 0.0;
    if norm > 0.0 {
        for _ in 0..if bits == 1 { 1 } else { 3 } {
            let mut yy = 0_i64;
            xy = 0.0;
            for (&v, code) in x.iter().zip(codes.iter_mut()) {
                let u = ((v / step + f64::from(limit) / 2.0).round() as i32).clamp(0, limit);
                *code = u as u16;
                let y = 2 * u - limit;
                xy += v * f64::from(y);
                yy += i64::from(y) * i64::from(y);
            }
            step = 2.0 * xy / yy as f64;
        }
    } else {
        codes.fill(0);
    }
    for bit in 0..bits {
        out.extend(codes.as_chunks::<8>().0.iter().map(|octet| {
            octet
                .iter()
                .enumerate()
                .fold(0_u8, |byte, (i, u)| byte | (((u >> bit) & 1) as u8) << i)
        }));
    }
    (norm, if xy == 0.0 { 0.0 } else { norm / xy })
}

pub(super) struct Query {
    tables: Vec<kernels::OctetLut>,
    carries: Vec<kernels::Carry>,
    bias: i64,
    sum: i64,
    scale: f64,
    norm: f64,
}

impl Query {
    pub fn new(rotated: &[f64]) -> Self {
        // All mapped and hot slots share the 65,536-coordinate OSEG limit.
        // Consequently a nibble index (dimension / 4) fits in u16.
        assert!(rotated.len() <= 65_536);
        let peak = rotated.iter().fold(0_f64, |m, x| m.max(x.abs()));
        let scale = if peak == 0.0 { 1.0 } else { peak / 32767.0 };
        let mut tables = Vec::with_capacity(rotated.len() / 8);
        let mut carries = Vec::new();
        let mut sum = 0;
        let mut bias = 0;
        for (octet, group) in rotated.as_chunks::<8>().0.iter().enumerate() {
            let mut table = kernels::OctetLut::default();
            for (half, nibble) in group.as_chunks::<4>().0.iter().enumerate() {
                let weights = nibble.map(|value| (value / scale).round() as i32);
                let minimum: i32 = weights.iter().map(|q| (*q).min(0)).sum();
                sum += i64::from(weights.iter().sum::<i32>());
                bias += i64::from(minimum);
                // Every biased subset lies in 0..=4*32767. The sparse
                // seventeenth bit preserves extreme queries without widening
                // the two byte-shuffle banks on the ordinary scan path.
                let mut values = [0; 16];
                values[0] = -minimum;
                for (bit, weight) in weights.into_iter().enumerate() {
                    let width = 1 << bit;
                    let (low, high) = values[..2 * width].split_at_mut(width);
                    for (target, &base) in high.iter_mut().zip(low.iter()) {
                        *target = base + weight;
                    }
                }
                let mut carry = 0;
                for (selector, &value) in values.iter().enumerate() {
                    table.low[16 * half + selector] = value as u8;
                    table.high[16 * half + selector] = (value >> 8) as u8;
                    carry |= ((value >> 16) as u16) << selector;
                }
                if carry != 0 {
                    carries.push(kernels::Carry {
                        nibble: (octet * 2 + half) as u16,
                        selectors: carry,
                    });
                }
            }
            tables.push(table);
        }
        Self {
            tables,
            carries,
            bias,
            sum,
            scale,
            norm: rotated.iter().map(|v| v * v).sum(),
        }
    }

    #[cfg(test)]
    pub fn lut_bytes(&self) -> usize {
        size_of_val(&self.tables[..]) + size_of_val(&self.carries[..])
    }

    pub fn squared_distance_from_dot(&self, norm: f64, dot: f64) -> f64 {
        self.norm + norm - 2.0 * dot
    }

    pub fn estimate(&self, code: &[u8], bits: u8, norm: f64, factor: f64, simd: bool) -> f64 {
        self.squared_distance_from_dot(norm, self.dot(code, bits, factor, simd))
    }

    fn corrected_dot(&self, biased: i64, bits: u8, factor: f64) -> f64 {
        if factor == 0.0 || self.norm == 0.0 {
            return 0.0;
        }
        let centered = 2 * biased + ((1i64 << bits) - 1) * (2 * self.bias - self.sum);
        factor * self.scale * centered as f64
    }

    pub fn dot(&self, code: &[u8], bits: u8, factor: f64, simd: bool) -> f64 {
        if factor == 0.0 || self.norm == 0.0 {
            return 0.0;
        }
        let mut raw = [0];
        kernels::products(&[code], bits, &self.tables, &self.carries, &mut raw, simd);
        self.corrected_dot(raw[0], bits, factor)
    }

    pub fn dots(&self, codes: &[&[u8]], bits: u8, factors: &[f64], out: &mut [f64], simd: bool) {
        assert_eq!(codes.len(), out.len());
        assert_eq!(codes.len(), factors.len());
        if self.norm == 0.0 {
            out.fill(0.0);
            return;
        }
        let mut buffer = [0; kernels::BATCH];
        for ((rows, factors), out) in codes
            .chunks(kernels::BATCH)
            .zip(factors.chunks(kernels::BATCH))
            .zip(out.chunks_mut(kernels::BATCH))
        {
            let raw = &mut buffer[..rows.len()];
            kernels::products(rows, bits, &self.tables, &self.carries, raw, simd);
            for ((out, &ip), &factor) in out.iter_mut().zip(raw.iter()).zip(factors) {
                *out = self.corrected_dot(ip, bits, factor);
            }
        }
    }
}
