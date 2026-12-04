//! Independent Sprint 10 ground truth. Build with stable Rust and -C target-cpu=native.
//! No product crate, BLAS or relaxed floating-point operations. Each SIMD lane
//! (when available) belongs to a different query token, never to a coordinate.
use std::{env, fs, io::Write, path::Path, thread, time::Instant};

const LANES: usize = 8;
const DOC_TILE: usize = 4;
const RATES: [usize; 5] = [5, 10, 50, 250, 1000];

fn numbers<const N: usize, T>(path: &Path, decode: impl Fn([u8; N]) -> T) -> Vec<T> {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let (chunks, tail) = bytes.as_chunks::<N>();
    assert!(tail.is_empty(), "{}: trailing bytes", path.display());
    chunks.iter().copied().map(decode).collect()
}

struct Originals {
    offsets: Vec<usize>,
    values: Vec<f32>,
}
impl Originals {
    fn read(path: &Path, name: &str) -> Self {
        let offsets = numbers(&path.join(format!("{name}.idx")), u64::from_le_bytes)
            .into_iter()
            .map(|i| usize::try_from(i).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(offsets.first(), Some(&0));
        assert!(offsets.len() >= 2 && offsets.windows(2).all(|p| p[1] > p[0]));
        let values = numbers(&path.join(format!("{name}.f32")), f32::from_le_bytes);
        assert!(values.iter().all(|x| x.is_finite()));
        Self { offsets, values }
    }
    fn len(&self) -> usize {
        self.offsets.len() - 1
    }
    fn dim(&self) -> usize {
        let tokens = self.offsets[self.len()];
        assert_eq!(self.values.len() % tokens, 0);
        self.values.len() / tokens
    }
    fn row(&self, i: usize, dim: usize) -> &[f32] {
        &self.values[self.offsets[i] * dim..self.offsets[i + 1] * dim]
    }
}

// Lay out eight independent queries/tokens side by side. Coordinate 0 is
// always visited first and dimension-1 last, including for partial batches.
fn pack(queries: &Originals, dim: usize) -> Vec<[f64; LANES]> {
    let n = queries.values.len() / dim;
    let mut packed = vec![[0.; LANES]; n.div_ceil(LANES) * dim];
    for (i, t) in queries.values.chunks_exact(dim).enumerate() {
        for (dst, &x) in packed[i / LANES * dim..][..dim].iter_mut().zip(t) {
            dst[i % LANES] = f64::from(x);
        }
    }
    packed
}

// Four document tokens share a query tile; merging uses only maximum, never
// a partial sum. Padding duplicates the final real token, preserving maxima.
#[inline]
fn maxima(query: &[[f64; LANES]], doc: &[f32], dim: usize) -> [f64; LANES] {
    let mut best = [f64::NEG_INFINITY; LANES];
    for tile in doc.chunks(DOC_TILE * dim) {
        let len = tile.len() / dim;
        let rows = std::array::from_fn::<_, DOC_TILE, _>(|j| {
            let off = j.min(len - 1) * dim;
            &tile[off..off + dim]
        });
        let mut sums = [[0.0; LANES]; DOC_TILE];
        for (coord, qs) in query.iter().enumerate() {
            for (sum, row) in sums.iter_mut().zip(rows) {
                let x = f64::from(row[coord]);
                for (dst, &q) in sum.iter_mut().zip(qs) {
                    *dst += q * x;
                }
            }
        }
        for row in sums {
            for (dst, x) in best.iter_mut().zip(row) {
                *dst = dst.max(x);
            }
        }
    }
    best
}

fn norm(v: &[f32]) -> f64 {
    let n = v
        .iter()
        .map(|&x| {
            let x = f64::from(x);
            x * x
        })
        .sum::<f64>()
        .sqrt();
    assert!(n > 0.);
    n
}

fn score_document(
    doc: &[f32],
    queries: &Originals,
    tiles: &[[f64; LANES]],
    qnorms: &[f64],
    dim: usize,
    scratch: &mut [f64],
    scores: &mut [f64],
) {
    for (qt, out) in tiles.chunks_exact(dim).zip(scratch.chunks_exact_mut(LANES)) {
        out.copy_from_slice(&maxima(qt, doc, dim));
    }
    if qnorms.is_empty() {
        for (dst, off) in scores.iter_mut().zip(queries.offsets.windows(2)) {
            // Token order is as stored in the original query.
            *dst = scratch[off[0]..off[1]].iter().copied().sum();
        }
    } else {
        let dn = norm(doc);
        for ((dst, &dot), &qn) in scores.iter_mut().zip(scratch.iter()).zip(qnorms) {
            *dst = dot / (dn * qn);
        }
    }
}

fn top10(mask: &[usize], score: impl Fn(usize) -> f64) -> Vec<usize> {
    let mut selected = mask.to_vec();
    let cmp = |a: &usize, b: &usize| score(*b).partial_cmp(&score(*a)).unwrap().then(a.cmp(b));
    if selected.len() > 10 {
        selected.select_nth_unstable_by(10, cmp);
        selected.truncate(10);
    }
    selected.sort_unstable_by(cmp);
    selected
}

fn main() {
    let args: Vec<_> = env::args_os().skip(1).collect();
    assert!(
        (2..=4).contains(&args.len()),
        "ordered_oracle DATA_DIR multi|mrl [THREADS [OUTPUT_F64]]"
    );
    let path = Path::new(&args[0]);
    let mode = args[1].to_str().unwrap();
    assert!(matches!(mode, "multi" | "mrl"));
    let threads = args.get(2).map_or_else(
        || thread::available_parallelism().unwrap().get().min(8),
        |s| s.to_str().unwrap().parse::<usize>().unwrap(),
    );
    assert!(threads > 0);
    let t = Instant::now();
    let docs = Originals::read(path, &format!("{mode}-doc"));
    let qs = Originals::read(path, &format!("{mode}-query"));
    let (n, nq, dim) = (docs.len(), qs.len(), docs.dim());
    assert_eq!(qs.dim(), dim);
    assert!(
        matches!(
            (mode, n, nq, dim),
            ("multi", 20_000 | 10_000, 160, 128)
                | ("multi", 2_000, 48, 32)
                | ("mrl", 10_000, 160, 768)
        ),
        "unrecognized frozen panel"
    );
    let qnorms = if mode == "mrl" {
        assert_eq!((qs.values.len(), docs.values.len()), (nq * dim, n * dim));
        qs.values.chunks_exact(dim).map(norm).collect()
    } else {
        Vec::new()
    };
    let packed = pack(&qs, dim);
    let mut scores = vec![0.0; n * nq]; // contiguous queries within each document
    let stride = n.div_ceil(threads.min(n));
    thread::scope(|scope| {
        for (i, block) in scores.chunks_mut(stride * nq).enumerate() {
            let (docs, qs, packed, qnorms) = (&docs, &qs, &packed, &qnorms);
            scope.spawn(move || {
                let mut scratch = vec![0.; packed.len() / dim * LANES];
                for (j, row) in block.chunks_exact_mut(nq).enumerate() {
                    score_document(
                        docs.row(i * stride + j, dim),
                        qs,
                        packed,
                        qnorms,
                        dim,
                        &mut scratch,
                        row,
                    );
                }
            });
        }
    });
    assert!(scores.iter().all(|x| x.is_finite()));
    // Load the comparison matrix only after independent computation finishes.
    let truth = numbers(&path.join(format!("{mode}-truth.f64")), f64::from_le_bytes);
    let masks = numbers(&path.join("masks.u32"), u32::from_le_bytes);
    assert_eq!((truth.len(), masks.len()), (n * nq, n * nq));
    assert!(truth.iter().all(|x| x.is_finite()));
    let mut max_error = 0.0f64;
    let mut differences = [0usize; 5];
    let mut mismatch_examples = 0;
    let mut report = args.get(3).map(|path| {
        let file = fs::OpenOptions::new().write(true).create_new(true)
            .open(Path::new(path).with_extension("tsv")).unwrap();
        let mut out=std::io::BufWriter::new(file);
        writeln!(out,"query\tsplit\tper_mille\tvisible\tordered_ids\tblas_ids\tordered_scores\tblas_scores\tmax_visible_abs_difference").unwrap();
        out
    });
    for q in 0..nq {
        let mask: Vec<_> = masks[q * n..(q + 1) * n]
            .iter()
            .map(|&x| x as usize)
            .collect();
        let mut permutation = vec![false; n];
        for &d in &mask {
            assert!(!permutation[d], "mask is not a permutation");
            permutation[d] = true;
            max_error = max_error.max((scores[d * nq + q] - truth[q * n + d]).abs());
        }
        for (r, rate) in RATES.iter().enumerate() {
            let visible = &mask[..n * rate / 1000];
            let ordered = top10(visible, |d| scores[d * nq + q]);
            let blas = top10(visible, |d| truth[q * n + d]);
            if let Some(log) = &mut report {
                let split = if q < 32 { "calibration" } else { "blind" };
                let ids = |rows: &[usize]| {
                    rows.iter()
                        .map(usize::to_string)
                        .collect::<Vec<_>>()
                        .join(",")
                };
                let ordered_scores = ordered
                    .iter()
                    .map(|&d| format!("{:.17e}", scores[d * nq + q]))
                    .collect::<Vec<_>>()
                    .join(",");
                let blas_scores = blas
                    .iter()
                    .map(|&d| format!("{:.17e}", truth[q * n + d]))
                    .collect::<Vec<_>>()
                    .join(",");
                let error = visible
                    .iter()
                    .map(|&d| (scores[d * nq + q] - truth[q * n + d]).abs())
                    .fold(0., f64::max);
                writeln!(log,"{q}\t{split}\t{rate}\t{}\t{}\t{}\t{ordered_scores}\t{blas_scores}\t{error:.17e}",visible.len(),ids(&ordered),ids(&blas)).unwrap();
            }
            if ordered != blas {
                differences[r] += 1;
                if mismatch_examples < 8 {
                    println!("mismatch q={q} per_mille={rate} ordered={ordered:?} blas={blas:?}");
                }
                mismatch_examples += 1;
            }
        }
    }
    if let Some(report) = &mut report {
        report.flush().unwrap();
    }
    if let Some(output) = args.get(3) {
        let mut f = std::io::BufWriter::new(
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(output)
                .unwrap(),
        );
        for q in 0..nq {
            for d in 0..n {
                f.write_all(&scores[d * nq + q].to_le_bytes()).unwrap();
            }
        }
        f.flush().unwrap();
    }
    println!(
        "mode={mode} docs={n} queries={nq} dimensions={dim} threads={threads} compared_scores={} max_abs_difference={max_error:.17e} elapsed_s={:.3}",
        n * nq,
        t.elapsed().as_secs_f64()
    );
    for (i, rate) in RATES.iter().enumerate() {
        println!(
            "per_mille={rate} groups={nq} calibration=32 blind={} id_and_order_mismatches={}",
            nq - 32,
            differences[i]
        );
    }
    assert_eq!(differences, [0; 5], "ordered Top-10 mismatch");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_coordinate_order_negative_max_and_partial_tiles() {
        let a = 1.0e20f32;
        let row = [
            a, 1., -a, 3., -1., 1., 1., 1., 1., 1., -1., -1., -1., -1., -1.,
        ];
        let q = Originals {
            offsets: vec![0, 2, 3],
            values: [&row[5..10], &row[10..15], &row[..5]].concat(),
        };
        let docs = [&row[..], &row[5..15]].concat();
        let tiles = pack(&q, 5);
        let mut got = [0.; 2];
        score_document(&docs, &q, &tiles, &[], 5, &mut [0.; LANES], &mut got);
        let dot = |x: &[f32], y: &[f32]| {
            x.iter()
                .zip(y)
                .fold(0., |a, (&x, &y)| a + f64::from(x) * f64::from(y))
        };
        for (qi, &s) in got.iter().enumerate() {
            let expected = q
                .row(qi, 5)
                .chunks_exact(5)
                .map(|t| {
                    docs.chunks_exact(5)
                        .map(|d| dot(t, d))
                        .fold(f64::NEG_INFINITY, f64::max)
                })
                .sum::<f64>();
            assert_eq!(s.to_bits(), expected.to_bits());
        }
        assert_eq!(dot(&row[5..10], &row[..5]), 2.);
        assert_eq!(maxima(&tiles, &[-1.; 5], 5)[0], -5.);
    }
}
