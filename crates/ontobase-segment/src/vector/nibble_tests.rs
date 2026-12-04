use super::{Random, quant};

// Build an OSEG row from its unpacked quantizer levels. Compute the reference
// on the original coordinate sequence, independently of plane lookups and SIMD.
fn pack_and_score(weights: &[i32], levels: &[u16], bits: u8) -> (Vec<u8>, i64) {
    let width = weights.len() / 8;
    let highest = (1i64 << bits) - 1;
    let mut packed = vec![0u8; width * usize::from(bits)];
    let mut dot = 0i64;
    for (index, (&weight, &level)) in weights.iter().zip(levels).enumerate() {
        dot += i64::from(weight) * (2 * i64::from(level) - highest);
        for bit in 0..bits {
            let offset = usize::from(bit) * width + index / 8;
            packed[offset] |= (((level >> bit) & 1) as u8) << (index % 8);
        }
    }
    (packed, dot)
}

fn compare_dots(rotated: &[f64], rows: usize) {
    let query = quant::Query::new(rotated);
    let peak = rotated.iter().copied().map(f64::abs).fold(0., f64::max);
    let scale = if peak == 0. { 1. } else { peak / 32767. };
    let weights: Vec<_> = rotated.iter().map(|x| (x / scale).round() as i32).collect();
    let mut rng = Random(0x75c8_1a44_3c68_5ed1);
    for bits in 1..=9 {
        let rows = if rotated.len() == 65536 && bits == 9 {
            32
        } else {
            rows
        };
        let maximum = (1u16 << bits) - 1;
        let mut codes = Vec::new();
        let mut factors = Vec::new();
        let mut expected = Vec::new();
        for row in 0..rows {
            let levels: Vec<_> = weights
                .iter()
                .map(|&w| match row {
                    0 => maximum,
                    1 => 0,
                    2 if w > 0 => maximum,
                    2 => 0,
                    _ => (rng.bits() as u16) & maximum,
                })
                .collect();
            let (packed, centered) = pack_and_score(&weights, &levels, bits);
            let factor = [1., 1., 1.375, 0., 0.0013][row % 5];
            let dot = if peak == 0. || factor == 0. {
                0.
            } else {
                factor * scale * centered as f64
            };
            if rotated.len() == 65536 && bits == 9 && row == 2 {
                assert!(centered > i64::from(i32::MAX));
            }
            for simd in [false, true] {
                assert_eq!(
                    query.dot(&packed, bits, factor, simd).to_bits(),
                    dot.to_bits(),
                    "single dim={} bits={bits} row={row} simd={simd}",
                    rotated.len()
                );
            }
            codes.push(packed);
            factors.push(factor);
            expected.push(dot.to_bits());
        }
        let refs: Vec<_> = codes.iter().map(Vec::as_slice).collect();
        // Production uses bounded tiles. Exercise tails on both sides of a
        // 16-lane half-tile with independent factors, including zero.
        for count in [1, 7, 15, 16, 17, 31, 32]
            .into_iter()
            .filter(|n| *n <= rows)
        {
            for simd in [false, true] {
                let mut dots = vec![f64::NAN; count];
                query.dots(&refs[..count], bits, &factors[..count], &mut dots, simd);
                for (row, (dot, &want)) in dots.iter().zip(&expected).enumerate() {
                    assert_eq!(
                        dot.to_bits(),
                        want,
                        "batch dim={} bits={bits} count={count} row={row} simd={simd}",
                        rotated.len()
                    );
                }
            }
        }
    }
}

#[test]
fn nibble_scalar_and_dispatched_batches_match_an_independent_integer_oracle() {
    #[cfg(target_arch = "x86_64")]
    println!(
        "x86_64_avx2={} widths=1..=9 batch_rows=1,7,15,16,17,31,32",
        std::is_x86_feature_detected!("avx2")
    );
    let mut rng = Random(42);
    for (dim, rows) in [(1, 32), (17, 32), (129, 32), (257, 32), (8191, 32)] {
        let input: Vec<_> = (0..dim).map(|_| rng.next()).collect();
        let mut rotated = Vec::new();
        quant::Rotation::new(dim, 811).apply(&input, &mut rotated);
        compare_dots(&rotated, rows);
    }
    compare_dots(&[0.; 16], 32);
}

#[test]
fn nibble_maximum_dimension_preserves_wide_signed_subset_sums() {
    // Every nibble contains four maxima of the same sign; a raw i16 LUT would
    // overflow. The nine-plane weighted total also exceeds signed 32 bits.
    let rotated: Vec<_> = (0..65536)
        .map(|i| if i % 16 < 12 { 32767. } else { -32767. })
        .collect();
    compare_dots(&rotated, 7);
}

#[test]
fn nibble_lut_8192d_fits_the_compact_query_budget() {
    let mut rotated: Vec<_> = (0..8192).map(|i| ((i % 2049) as f64) - 1024.).collect();
    rotated[0] = 32767.;
    let query = quant::Query::new(&rotated);
    let bytes = query.lut_bytes();
    let extreme = quant::Query::new(&[32767.; 8192]);
    let extreme_bytes = extreme.lut_bytes();
    println!(
        "dim=8192 query_lut_bytes={bytes} all_extrema_with_carries_bytes={extreme_bytes} previous=1048576"
    );
    assert_eq!(bytes, 65_536);
    assert!((bytes + 1..=72 * 1024).contains(&extreme_bytes));
}
