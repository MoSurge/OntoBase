#[cfg_attr(candidate, path = "new/kernels.rs")]
#[cfg_attr(not(candidate), path = "legacy/kernels.rs")]
mod kernels;
#[cfg_attr(candidate, path = "new/quant.rs")]
#[cfg_attr(not(candidate), path = "legacy/quant.rs")]
mod quant;
use quant::Query;
use std::hint::black_box;
use std::time::Instant;
const DIM: usize = 8192;
const BITS: usize = 4;
const PLANE: usize = DIM / 8;
const WIDTH: usize = PLANE * BITS;
const N: usize = 5000;
const SEED: u64 = 42;
const SAMPLES: usize = 31;
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut v = self.0;
        v = (v ^ (v >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        v = (v ^ (v >> 27)).wrapping_mul(0x94d049bb133111eb);
        v ^ (v >> 31)
    }
}
fn measure<F: FnMut()>(what: &str, n: usize, repetitions: usize, mut run: F) {
    for _ in 0..3 {
        run();
    }
    let mut times = Vec::new();
    for _ in 0..SAMPLES {
        let now = Instant::now();
        for _ in 0..repetitions {
            run();
        }
        times.push(now.elapsed().as_secs_f64() * 1e6 / repetitions as f64);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "kind={what} rows={n} median_us={:.2} p95_us={:.2}",
        times[SAMPLES / 2],
        times[(95 * SAMPLES).div_ceil(100) - 1]
    );
}
fn single(q: &Query, codes: &[u8], factors: &[f64], out: &mut [f64]) {
    for ((code, &factor), score) in codes.chunks_exact(WIDTH).zip(factors).zip(out) {
        *score = q.dot(code, BITS as u8, factor, true);
    }
}
#[cfg(candidate)]
fn batch(q: &Query, codes: &[u8], factors: &[f64], out: &mut [f64]) {
    for ((data, fs), dots) in codes
        .chunks(WIDTH * 32)
        .zip(factors.chunks(32))
        .zip(out.chunks_mut(32))
    {
        let mut rows: [&[u8]; 32] = [&[]; 32];
        for (slot, row) in rows.iter_mut().zip(data.chunks_exact(WIDTH)) {
            *slot = row;
        }
        q.dots(&rows[..dots.len()], BITS as u8, fs, dots, true);
    }
}
fn main() {
    let mut rng = Rng(SEED);
    // Irwin-Hall(8) - 4 models rotated coordinates, with stable binary-fraction inputs.
    let rotated: Vec<f64> = (0..DIM)
        .map(|_| {
            (0..8)
                .map(|_| ((rng.next() >> 48) as f64 - 32767.5) / 65536.)
                .sum()
        })
        .collect();
    let mut codes = vec![0; N * WIDTH];
    for octet in codes.chunks_exact_mut(8) {
        octet.copy_from_slice(&rng.next().to_le_bytes());
    }
    let factors: Vec<f64> = (0..N)
        .map(|i| {
            if i % 127 == 0 {
                0.0
            } else {
                ((rng.next() >> 48) as f64 + 1.) / 131072.
            }
        })
        .collect();
    let scale = rotated.iter().fold(0.0_f64, |m, x| m.max(x.abs())) / 32767.;
    let coords: Vec<i32> = rotated.iter().map(|x| (x / scale).round() as i32).collect();
    let expected: Vec<u64> = codes
        .chunks_exact(WIDTH)
        .zip(&factors)
        .map(|(row, &factor)| {
            if factor == 0. {
                return 0f64.to_bits();
            }
            let mut dot = 0i64;
            for (i, &coord) in coords.iter().enumerate() {
                let mut code = 0i32;
                for plane in 0..BITS {
                    code |= i32::from((row[plane * PLANE + i / 8] >> (i % 8)) & 1) << plane;
                }
                dot += i64::from(coord) * i64::from(2 * code - 15);
            }
            (factor * scale * dot as f64).to_bits()
        })
        .collect();
    let checksum = expected.iter().fold(0_u64, |acc, x| acc.rotate_left(1) ^ x);
    #[cfg(target_arch = "x86_64")]
    let avx2 = std::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let avx2 = false;
    println!(
        "seed={SEED} dimension={DIM} bits={BITS} AVX2={} checksum={checksum:016x} reference=coordinate-i64/exact-f64",
        avx2
    );
    measure("Query::new", 0, 64, || {
        black_box(Query::new(black_box(&rotated)));
    });
    let q = Query::new(&rotated);
    for n in [1000, N] {
        let c = &codes[..n * WIDTH];
        let f = &factors[..n];
        let mut out = vec![0.; n];
        let verify = |x: &[f64]| {
            for (i, (&val, &bits)) in x.iter().zip(&expected).enumerate() {
                assert_eq!(val.to_bits(), bits, "row {i}");
            }
        };
        single(&q, c, f, &mut out);
        verify(&out);
        measure("single", n, 1, || {
            single(
                black_box(&q),
                black_box(c),
                black_box(f),
                black_box(&mut out),
            );
            black_box(&out);
        });
        #[cfg(candidate)]
        {
            batch(&q, c, f, &mut out);
            verify(&out);
            measure("batch32", n, 1, || {
                batch(
                    black_box(&q),
                    black_box(c),
                    black_box(f),
                    black_box(&mut out),
                );
                black_box(&out);
            });
        }
    }
}
