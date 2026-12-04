//! Exact integer RaBitQ scoring and full-precision reranking kernels.

pub(super) const BATCH: usize = 32;

/// The two 128-bit lanes address the low and high nibbles of one OSEG byte.
/// Each lane holds the sixteen subset sums, split into low/high value bytes.
#[derive(Default)]
pub(super) struct OctetLut {
    pub low: [u8; 32],
    pub high: [u8; 32],
}

pub(super) struct Carry {
    pub nibble: u16,
    pub selectors: u16,
}

pub(super) fn products(
    codes: &[&[u8]],
    bits: u8,
    tables: &[OctetLut],
    carries: &[Carry],
    out: &mut [i64],
    simd: bool,
) {
    assert_eq!(codes.len(), out.len());
    let planes = usize::from(bits);
    assert!((1..=9).contains(&planes) && codes.len() <= BATCH);
    assert!(codes.iter().all(|code| code.len() == planes * tables.len()));
    if tables.is_empty() || codes.is_empty() {
        out.fill(0);
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if simd && std::is_x86_feature_detected!("avx2") && tables.len() >= 16 {
        avx::products(codes, planes, tables, out);
    } else {
        scalar_products(codes, planes, tables, out);
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = simd;
        scalar_products(codes, planes, tables, out);
    }
    if !carries.is_empty() {
        for (dot, code) in out.iter_mut().zip(codes) {
            for (b, plane) in code.chunks_exact(tables.len()).enumerate() {
                let mut count = 0i64;
                for carry in carries {
                    let octet = plane[usize::from(carry.nibble >> 1)];
                    let selector = (octet >> (4 * (carry.nibble & 1))) & 15;
                    count += i64::from((carry.selectors >> selector) & 1);
                }
                *dot += count << (16 + b);
            }
        }
    }
}

fn scalar_plane(plane: &[u8], tables: &[OctetLut]) -> i64 {
    plane
        .iter()
        .zip(tables)
        .map(|(&code, table)| {
            let lo = usize::from(code & 15);
            let hi = 16 + usize::from(code >> 4);
            i64::from(table.low[lo])
                + i64::from(table.low[hi])
                + ((i64::from(table.high[lo]) + i64::from(table.high[hi])) << 8)
        })
        .sum()
}

fn scalar_products(codes: &[&[u8]], planes: usize, tables: &[OctetLut], out: &mut [i64]) {
    for (dot, row) in out.iter_mut().zip(codes) {
        *dot = (0..planes)
            .map(|b| scalar_plane(&row[b * tables.len()..(b + 1) * tables.len()], tables) << b)
            .sum();
    }
}

pub(super) fn l2(raw: &[u8], query: &[f32]) -> f64 {
    debug_assert_eq!(raw.len(), query.len() * 4);
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") {
        return avx::l2(raw, query);
    }
    scalar_l2(raw, query)
}

pub(super) fn dot_floats(raw: &[u8], query: &[f32]) -> f64 {
    debug_assert_eq!(raw.len(), query.len() * 4);
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") {
        return avx::dot_floats(raw, query);
    }
    let mut lanes = [0.; 4];
    for (w, q) in raw.as_chunks::<4>().0.iter().zip(query).enumerate() {
        let (word, x) = q;
        lanes[w % 4] += f64::from(f32::from_be_bytes(*word)) * f64::from(*x);
    }
    lanes.into_iter().sum()
}
fn scalar_l2(raw: &[u8], query: &[f32]) -> f64 {
    let (blocks, tail) = raw.as_chunks::<16>();
    let mut lanes = [0.0; 4];
    for (block, q) in blocks.iter().zip(query.as_chunks::<4>().0) {
        for ((lane, &word), &v) in lanes.iter_mut().zip(block.as_chunks::<4>().0).zip(q) {
            let diff = f64::from(f32::from_be_bytes(word)) - f64::from(v);
            *lane += diff * diff;
        }
    }
    let rest = tail
        .as_chunks::<4>()
        .0
        .iter()
        .zip(&query[blocks.len() * 4..])
        .map(|(&word, &q)| {
            let diff = f64::from(f32::from_be_bytes(word)) - f64::from(q);
            diff * diff
        })
        .sum::<f64>();
    lanes.into_iter().sum::<f64>() + rest
}

#[cfg(target_arch = "x86_64")]
#[allow(unsafe_code)]
mod avx {
    use std::arch::x86_64::*;

    use super::{BATCH, OctetLut};

    pub(super) fn products(rows: &[&[u8]], bits: usize, tables: &[OctetLut], out: &mut [i64]) {
        // SAFETY: sole caller checks AVX2, 1..=9 bits, BATCH rows, matching
        // output and the full plane byte extent of every input row.
        if let [row] = rows
            && bits == 4
        {
            // SAFETY: row contains four planes at least sixteen bytes long.
            out[0] = unsafe { single_four(row, tables) };
        } else {
            // SAFETY: all dimensions and the CPU feature were checked above.
            unsafe { batch(rows, bits, tables, out) };
        }
    }

    /// One row supplies four streams. Group their four plane bytes per octet,
    /// so each 32-bit lane can reduce a whole nibble using weights 1,2,4,8.
    #[target_feature(enable = "avx2")]
    unsafe fn single_four(code: &[u8], tables: &[OctetLut]) -> i64 {
        let width = tables.len();
        let weights = _mm256_set1_epi32(0x0804_0201);
        let ones = _mm256_set1_epi16(1);
        let mask = _mm256_set1_epi8(15);
        let mut lower = _mm256_setzero_si256();
        let mut upper = lower;
        let (blocks, tail) = tables.as_chunks::<16>();
        for (block, tables) in blocks.iter().enumerate() {
            let planes: [__m128i; 4] = std::array::from_fn(|bit| {
                // SAFETY: block indexes a full 16-byte group inside each
                // checked plane. The OSEG bytes may be unaligned.
                unsafe { _mm_loadu_si128(code.as_ptr().add(bit * width + block * 16).cast()) }
            });
            let a = _mm_unpacklo_epi8(planes[0], planes[1]);
            let b = _mm_unpacklo_epi8(planes[2], planes[3]);
            let c = _mm_unpackhi_epi8(planes[0], planes[1]);
            let d = _mm_unpackhi_epi8(planes[2], planes[3]);
            let grouped = [
                _mm_unpacklo_epi16(a, b),
                _mm_unpackhi_epi16(a, b),
                _mm_unpacklo_epi16(c, d),
                _mm_unpackhi_epi16(c, d),
            ];
            for (col, group) in grouped.into_iter().zip(tables.as_chunks::<4>().0) {
                let ix = _mm256_and_si256(_mm256_set_m128i(_mm_srli_epi16::<4>(col), col), mask);
                for (high, acc) in [(false, &mut lower), (true, &mut upper)] {
                    let values: [__m256i; 4] = std::array::from_fn(|i| {
                        let bank = if high { &group[i].high } else { &group[i].low };
                        // SAFETY: each 32-byte bank is a complete pair of shuffle lanes.
                        _mm256_shuffle_epi8(unsafe { _mm256_loadu_si256(bank.as_ptr().cast()) }, ix)
                    });
                    let ab = _mm256_blend_epi32::<0x22>(values[0], values[1]);
                    let cd = _mm256_blend_epi32::<0x88>(values[2], values[3]);
                    let picked = _mm256_blend_epi32::<0xcc>(ab, cd);
                    // The largest pair is 255*(4+8), well within signed i16.
                    let pairs = _mm256_maddubs_epi16(picked, weights);
                    *acc = _mm256_add_epi32(*acc, _mm256_madd_epi16(pairs, ones));
                }
            }
        }
        let reduce = |v| {
            let mut lanes = [0i32; 8];
            // SAFETY: lanes holds exactly 32 writable bytes.
            unsafe { _mm256_storeu_si256(lanes.as_mut_ptr().cast(), v) };
            lanes.into_iter().map(i64::from).sum::<i64>()
        };
        let mut total = reduce(lower) + (reduce(upper) << 8);
        if !tail.is_empty() {
            for (bit, plane) in code.chunks_exact(width).enumerate() {
                total += super::scalar_plane(&plane[blocks.len() * 16..], tail) << bit;
            }
        }
        total
    }

    #[target_feature(enable = "avx2")]
    unsafe fn tile(streams: &[&[u8]], start: usize, tables: &[OctetLut]) -> [i32; 16] {
        let mut low0 = _mm256_setzero_si256();
        let mut low1 = low0;
        let mut high0 = low0;
        let mut high1 = low0;
        let mask = _mm256_set1_epi8(15);
        let zero = _mm256_setzero_si256();
        // Pad the last partial bundle with its first authorized stream. Only
        // real stream lanes are copied to the caller's accumulators.
        let mut sources = [streams[0].as_ptr(); 16];
        for (dst, src) in sources.iter_mut().zip(streams) {
            *dst = src.as_ptr();
        }
        for (block, group) in tables.as_chunks::<16>().0.iter().enumerate() {
            let lanes: [__m256i; 8] = std::array::from_fn(|i| {
                let offset = start + block * 16;
                // SAFETY: both pointers belong to streams covering the
                // complete 16-byte group at offset, with no alignment assumed.
                unsafe {
                    _mm256_set_m128i(
                        _mm_loadu_si128(sources[i + 8].add(offset).cast()),
                        _mm_loadu_si128(sources[i].add(offset).cast()),
                    )
                }
            });
            let mut score = |col: __m128i, lut: &OctetLut| {
                let indices =
                    _mm256_and_si256(_mm256_set_m128i(_mm_srli_epi16::<4>(col), col), mask);
                // SAFETY: both arrays consist of 32 readable consecutive bytes.
                let (low, high) = unsafe {
                    (
                        _mm256_loadu_si256(lut.low.as_ptr().cast()),
                        _mm256_loadu_si256(lut.high.as_ptr().cast()),
                    )
                };
                let lo = _mm256_shuffle_epi8(low, indices);
                let hi = _mm256_shuffle_epi8(high, indices);
                low0 = _mm256_add_epi16(low0, _mm256_unpacklo_epi8(lo, zero));
                low1 = _mm256_add_epi16(low1, _mm256_unpackhi_epi8(lo, zero));
                high0 = _mm256_add_epi16(high0, _mm256_unpacklo_epi8(hi, zero));
                high1 = _mm256_add_epi16(high1, _mm256_unpackhi_epi8(hi, zero));
            };
            // Each 128-bit lane transposes eight streams in parallel. After
            // the dword interleave each register holds two adjacent columns.
            for (upper, half) in [false, true].into_iter().zip(group.as_chunks::<8>().0) {
                let pair = |a, b| {
                    if upper {
                        _mm256_unpackhi_epi8(a, b)
                    } else {
                        _mm256_unpacklo_epi8(a, b)
                    }
                };
                let ab = pair(lanes[0], lanes[1]);
                let cd = pair(lanes[2], lanes[3]);
                let ef = pair(lanes[4], lanes[5]);
                let gh = pair(lanes[6], lanes[7]);
                let quads = [
                    (_mm256_unpacklo_epi16(ab, cd), _mm256_unpacklo_epi16(ef, gh)),
                    (_mm256_unpackhi_epi16(ab, cd), _mm256_unpackhi_epi16(ef, gh)),
                ];
                for ((abcd, efgh), four) in quads.into_iter().zip(half.as_chunks::<4>().0) {
                    let pairs = [
                        _mm256_unpacklo_epi32(abcd, efgh),
                        _mm256_unpackhi_epi32(abcd, efgh),
                    ];
                    for (cols, two) in pairs.into_iter().zip(four.as_chunks::<2>().0) {
                        let ordered = _mm256_permute4x64_epi64::<0xd8>(cols);
                        score(_mm256_castsi256_si128(ordered), &two[0]);
                        score(_mm256_extracti128_si256::<1>(ordered), &two[1]);
                    }
                }
            }
        }
        // Each half accumulates <=128 unsigned bytes. Adding the two nibble
        // lanes here yields <=65280, before unsigned widening to i32.
        let mut result = [0i32; 16];
        for ((low, high), dst) in [(low0, high0), (low1, high1)]
            .into_iter()
            .zip(result.as_chunks_mut::<8>().0)
        {
            let sum = |lanes| {
                _mm256_cvtepu16_epi32(_mm_add_epi16(
                    _mm256_castsi256_si128(lanes),
                    _mm256_extracti128_si256::<1>(lanes),
                ))
            };
            let value = _mm256_add_epi32(sum(low), _mm256_slli_epi32::<8>(sum(high)));
            // SAFETY: dst has eight i32 elements; no alignment is required.
            unsafe { _mm256_storeu_si256(dst.as_mut_ptr().cast(), value) };
        }
        result
    }

    #[target_feature(enable = "avx2")]
    unsafe fn batch(rows: &[&[u8]], bits: usize, tables: &[OctetLut], out: &mut [i64]) {
        const TILE: usize = 128; // 8 KiB of query tables, reused across the whole row batch.
        let mut streams = [&[][..]; BATCH * 9];
        let n = rows.len() * bits;
        for (chunk, row) in streams[..n].chunks_exact_mut(bits).zip(rows) {
            for (dst, src) in chunk.iter_mut().zip(row.chunks_exact(tables.len())) {
                *dst = src;
            }
        }
        let mut totals = [0i64; BATCH * 9];
        let bulk = tables.len() / 16 * 16;
        for (tile_no, lut) in tables[..bulk].chunks(TILE).enumerate() {
            let start = tile_no * TILE;
            for (src, dst) in streams[..n].chunks(16).zip(totals[..n].chunks_mut(16)) {
                // SAFETY: the streams have tables.len() bytes and lut is a
                // complete 16-byte group slice of <=128 octets at this offset.
                let sums = unsafe { tile(src, start, lut) };
                for (total, ip) in dst.iter_mut().zip(sums) {
                    *total += i64::from(ip);
                }
            }
        }
        if bulk != tables.len() {
            for (dst, src) in totals[..n].iter_mut().zip(&streams) {
                *dst += super::scalar_plane(&src[bulk..], &tables[bulk..]);
            }
        }
        for (dst, sums) in out.iter_mut().zip(totals.chunks_exact(bits)) {
            *dst = sums.iter().enumerate().map(|(b, &s)| s << b).sum();
        }
    }

    pub(super) fn l2(raw: &[u8], query: &[f32]) -> f64 {
        assert_eq!(raw.len() / 4, query.len());
        // SAFETY: caller performed runtime AVX2 detection; inner loops use
        // complete four-float chunks, with a bounded scalar tail.
        unsafe { float_kernel::<false>(raw, query) }
    }
    pub(super) fn dot_floats(raw: &[u8], query: &[f32]) -> f64 {
        assert_eq!(raw.len(), query.len() * 4);
        // SAFETY: caller detected AVX2; both operands have matching checked lengths.
        unsafe { float_kernel::<true>(raw, query) }
    }

    #[target_feature(enable = "avx2")]
    unsafe fn float_kernel<const DOT: bool>(raw: &[u8], query: &[f32]) -> f64 {
        let reverse = _mm_setr_epi8(3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8, 15, 14, 13, 12);
        let mut acc = _mm256_setzero_pd();
        let (words, tail) = raw.as_chunks::<16>();
        for (word, q) in words.iter().zip(query.as_chunks::<4>().0) {
            // SAFETY: both arrays hold 16 readable bytes; loadu requires no alignment.
            let (v, q) = unsafe {
                (
                    _mm_loadu_si128(word.as_ptr().cast()),
                    _mm_loadu_ps(q.as_ptr()),
                )
            };
            let v = _mm_castsi128_ps(_mm_shuffle_epi8(v, reverse));
            let (v, q) = (_mm256_cvtps_pd(v), _mm256_cvtps_pd(q));
            let product = if DOT {
                _mm256_mul_pd(v, q)
            } else {
                let diff = _mm256_sub_pd(v, q);
                _mm256_mul_pd(diff, diff)
            };
            acc = _mm256_add_pd(acc, product);
        }
        let mut lanes = [0f64; 4];
        // SAFETY: lanes holds four writable f64s, storeu permits any alignment.
        unsafe { _mm256_storeu_pd(lanes.as_mut_ptr(), acc) };
        let q = &query[words.len() * 4..];
        lanes.into_iter().sum::<f64>()
            + if DOT {
                tail.as_chunks::<4>()
                    .0
                    .iter()
                    .zip(q)
                    .map(|(v, &q)| f64::from(f32::from_be_bytes(*v)) * f64::from(q))
                    .sum()
            } else {
                super::scalar_l2(tail, q)
            }
    }
}
