use super::*;
use crate::vector::{quant::Rotation, routing::encode_router};

const INDEX: usize = 300;
const DIM: usize = INDEX.next_power_of_two();
const N: usize = 2;

fn code(row: usize, i: usize) -> u8 {
    ((i / (row + 1) + 3 * row + i / 31) % 16) as u8
}

// Exercise the writer on actual bit planes. Distinct row correction factors
// make a raw sign mean or a separately normalized prototype observable.
fn write_fixture(factors: [f64; N]) -> Vec<u8> {
    let mut rows = [0u8; N * 64];
    let mut codes = vec![0u8; N * DIM / 2];
    for (r, &factor) in factors.iter().enumerate() {
        rows[r * 64 + 24..r * 64 + 32].copy_from_slice(&factor.to_be_bytes());
        for i in 0..DIM {
            for plane in 0..4 {
                let slot = r * DIM / 2 + plane * DIM / 8 + i / 8;
                codes[slot] |= ((code(r, i) >> plane) & 1) << (i % 8);
            }
        }
    }
    // Include a preceding slot so trailer padding and metadata slot offsets
    // are exercised at the second field's true aligned position.
    let prefix = 128;
    let mut nav = vec![0; prefix + N * DEGREE * 4];
    nav.extend(1_f64.to_be_bytes());
    encode_router(&[[128u8; 64]; N], &[0, 1], &mut nav);
    let start = nav.len().next_multiple_of(64);
    append(&mut nav, prefix, N, INDEX, &rows, &codes).unwrap();
    nav[start..].to_vec()
}

fn router(bytes: Vec<u8>) -> MicroRouter {
    MicroRouter::open(bytes.into(), N, INDEX).unwrap()
}

#[test]
fn prototype_preserves_corrected_rotated_inner_product_in_padded_space() {
    let factors = [0.25, 0.875];
    let index = router(write_fixture(factors));
    index.validate().unwrap();
    assert_eq!((index.len(), index.range(0).unwrap()), (1, 0..2));
    let mean: Vec<f64> = (0..DIM)
        .map(|i| {
            (0..N)
                .map(|r| (2. * f64::from(code(r, i)) - 15.) * factors[r])
                .sum::<f64>()
                / N as f64
        })
        .collect();
    let peak = mean.iter().map(|x| x.abs()).fold(0., f64::max);
    let rec = index.record(0).unwrap();
    assert_eq!(f64::from_be_bytes(fixed(rec, 8).unwrap()), peak / 127.);
    for (&coord, &stored) in mean.iter().zip(&rec[HEADER..]) {
        assert_eq!((coord / peak * 127.).round() as i8, stored as i8);
    }
    let q: Vec<f32> = (0..INDEX).map(|i| (i % 29) as f32 - 14.).collect();
    let mut rotated = Vec::new();
    Rotation::new(q.len(), 42).apply(&q, &mut rotated);
    assert_eq!(rotated.len(), DIM);
    assert!(rotated[INDEX..].iter().any(|&x| x != 0.));
    let exact: f64 = mean.iter().zip(&rotated).map(|(x, q)| x * q).sum();
    let bound = peak / 254. * rotated.iter().map(|x| x.abs()).sum::<f64>();
    assert!((index.score(0, &rotated).unwrap() - exact).abs() <= bound + 1e-10);
    assert_eq!(index.score(0, &[0.; DIM]).unwrap(), 0.);
    let zero = router(write_fixture([0.; N]));
    zero.validate().unwrap();
    assert_eq!(zero.score(0, &rotated).unwrap(), 0.);
}

#[test]
fn full_validation_rejects_noncanonical_centroid_scale_and_peak() {
    let mut bytes = write_fixture([0.; N]);
    bytes[HEADER + 8..HEADER + 16].copy_from_slice(&(-0.0_f64).to_be_bytes());
    assert!(router(bytes.clone()).validate().is_err());
    bytes[HEADER + 8..HEADER + 16].copy_from_slice(&0.5_f64.to_be_bytes());
    assert!(router(bytes.clone()).validate().is_err());
    bytes[2 * HEADER] = 126;
    assert!(router(bytes.clone()).validate().is_err());
    bytes[2 * HEADER] = (-127i8) as u8;
    router(bytes).validate().unwrap();
}
