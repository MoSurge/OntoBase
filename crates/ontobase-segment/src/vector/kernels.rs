//! The only architecture-specific vector code. Both kernels have scalar fallbacks.

pub(super) fn inner_product(plane: &[u8], tables: &[i32], simd: bool) -> i64 {
    debug_assert_eq!(plane.len() * 256, tables.len());
    #[cfg(target_arch = "x86_64")]
    if simd && std::is_x86_feature_detected!("avx2") {
        return avx::dot(plane, tables);
    }
    let _ = simd;
    scalar_dot(plane, tables)
}

fn scalar_dot(plane: &[u8], tables: &[i32]) -> i64 {
    plane
        .iter()
        .zip(tables.as_chunks::<256>().0)
        .map(|(&code, lut)| i64::from(lut[usize::from(code)]))
        .sum()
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

    pub(super) fn dot(plane: &[u8], tables: &[i32]) -> i64 {
        assert_eq!(tables.len() / 256, plane.len());
        // SAFETY: caller performed runtime AVX2 detection. Each byte indexes
        // its own 256-entry table; chunks below are eight contiguous tables.
        unsafe { gather_dot(plane, tables) }
    }

    #[target_feature(enable = "avx2")]
    unsafe fn gather_dot(plane: &[u8], tables: &[i32]) -> i64 {
        let offsets = _mm256_setr_epi32(0, 256, 512, 768, 1024, 1280, 1536, 1792);
        let mut acc = _mm256_setzero_si256();
        let (blocks, tail) = plane.as_chunks::<8>();
        for (block, lut) in blocks.iter().zip(tables.as_chunks::<2048>().0) {
            let codes = _mm_cvtsi64_si128(i64::from_ne_bytes(*block));
            let position = _mm256_add_epi32(offsets, _mm256_cvtepu8_epi32(codes));
            // SAFETY: position[lane] = 256*lane+u8 lies in this 2048-item table.
            let scores = unsafe { _mm256_i32gather_epi32::<4>(lut.as_ptr(), position) };
            acc = _mm256_add_epi32(acc, scores);
        }
        let mut lanes = [0i32; 8];
        // SAFETY: lanes contains exactly 32 writable bytes; storeu permits any alignment.
        unsafe { _mm256_storeu_si256(lanes.as_mut_ptr().cast(), acc) };
        // Max dimension is 65536. Each lane sums at most 8192 signed 15-bit terms.
        lanes.into_iter().map(i64::from).sum::<i64>()
            + super::scalar_dot(tail, &tables[blocks.len() * 2048..])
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
