//! Filtered search entry points in a two-level Euclidean coarse quantizer.
use super::{
    DenseField,
    navigation::{Sketch, WIDTH, distance, project, quantize},
};
use crate::{
    SegmentError::{Invalid, TooLarge},
    SegmentResult,
    format::fixed,
};
use ontobase_traits::{Bytes, RoaringBitmap};

// Keep the top-level codebook cache-resident. Smaller fields allocate only
// the prototypes they need. Every partition has the same directory shape;
// empirical bucket populations are encoded by monotone posting offsets.
fn shape(rows: usize) -> (usize, usize) {
    let coarse = rows.div_ceil(2048).clamp(1, 128);
    (coarse, rows.div_ceil(coarse * 96).clamp(1, 32))
}

fn closest(point: &Sketch, centers: &[Sketch], row: u32) -> usize {
    let start = row as usize % centers.len();
    let mut best = (distance(point, &centers[start]), start);
    for (i, center) in centers.iter().enumerate() {
        let d = distance(point, center);
        if d < best.0 {
            best = (d, i);
        }
    }
    best.1
}

/// Learn aggregate prototypes on a bounded stratified sample. Farthest-first
/// initialization preserves separated modes; Lloyd updates replace selected
/// samples with means. Empty cells have no postings.
fn fit(points: &[Sketch], rows: &[u32], k: usize) -> Vec<Sketch> {
    if rows.is_empty() {
        return vec![[128; WIDTH]; k];
    }
    let samples = rows.len().min(24 * k);
    let sample: Vec<_> = (0..samples)
        .map(|i| {
            let rank = (2 * i as u64 + 1) * rows.len() as u64 / (2 * samples as u64);
            rows[rank as usize]
        })
        .collect();
    let mut nearest = vec![u32::MAX; samples];
    let mut centers = Vec::with_capacity(k);
    let mut next = sample[samples / 2];
    for _ in 0..k {
        let center = points[next as usize];
        centers.push(center);
        let mut farthest = 0;
        for (&id, cached) in sample.iter().zip(&mut nearest) {
            *cached = (*cached).min(distance(&points[id as usize], &center));
            if *cached > farthest {
                farthest = *cached;
                next = id;
            }
        }
    }
    for _ in 0..3 {
        let mut sums = vec![[0u32; WIDTH]; k];
        let mut counts = vec![0u32; k];
        for &id in &sample {
            let p = &points[id as usize];
            let cell = closest(p, &centers, id);
            counts[cell] += 1;
            for (sum, &value) in sums[cell].iter_mut().zip(p) {
                *sum += u32::from(value);
            }
        }
        for ((center, sum), count) in centers.iter_mut().zip(sums).zip(counts) {
            if count != 0 {
                *center = sum.map(|v| ((v + count / 2) / count) as u8);
            }
        }
    }
    centers
}

fn partition(points: &[Sketch], rows: &[u32], centers: &[Sketch]) -> Vec<Vec<u32>> {
    let mut cells = vec![Vec::new(); centers.len()];
    for &row in rows {
        let cell = closest(&points[row as usize], centers, row);
        cells[cell].push(row);
    }
    cells
}

pub(super) fn encode_router(points: &[Sketch], order: &[u32], output: &mut Vec<u8>) {
    let (coarse, fine) = shape(points.len());
    let centers = fit(points, order, coarse);
    for &center in &centers {
        output.extend(center);
    }
    let mut postings = Vec::with_capacity(points.len());
    let mut offsets = Vec::with_capacity(coarse * fine + 1);
    for members in partition(points, order, &centers) {
        let local = fit(points, &members, fine);
        for &center in &local {
            output.extend(center);
        }
        for ids in partition(points, &members, &local) {
            offsets.push(postings.len() as u32);
            postings.extend(ids);
        }
    }
    offsets.push(postings.len() as u32);
    for offset in offsets {
        output.extend(offset.to_be_bytes());
    }
    for row in postings {
        output.extend(row.to_be_bytes());
    }
}

/// Revision 2 appends a two-level Euclidean coarse quantizer. The row count
/// determines both directory dimensions; all prototypes are aggregate codes,
/// and offsets address only the field's own posting permutation.
pub(super) struct Routing {
    scale: f64,
    centers: Bytes,
    offsets: Bytes,
    postings: Bytes,
    rows: usize,
    pub(super) micro: Option<super::micro::MicroRouter>,
}

impl Routing {
    pub(super) fn encoded_size(n: usize) -> SegmentResult<usize> {
        let (m, k) = shape(n);
        let directory = 8 + (m + m * k) * WIDTH + (m * k + 1) * 4;
        n.checked_mul(4)
            .and_then(|s| s.checked_add(directory))
            .ok_or(TooLarge)
    }
    pub(super) fn open(n: usize, bytes: Bytes) -> SegmentResult<Self> {
        if bytes.len() != Self::encoded_size(n)? {
            return Err(Invalid("navigation directory length"));
        }
        let scale = f64::from_be_bytes(fixed(&bytes, 0)?);
        if scale <= 0. || !scale.is_finite() {
            return Err(Invalid("navigation coordinate scale"));
        }
        let (m, k) = shape(n);
        let end_centers = 8 + (m + m * k) * WIDTH;
        let end_offsets = end_centers + (m * k + 1) * 4;
        Ok(Self {
            scale,
            centers: bytes.slice(8..end_centers),
            offsets: bytes.slice(end_centers..end_offsets),
            postings: bytes.slice(end_offsets..),
            rows: n,
            micro: None,
        })
    }
    fn offset(&self, cell: usize) -> usize {
        u32::from_be_bytes(self.offsets.as_chunks::<4>().0[cell]) as usize
    }
    pub(super) fn cells(&self) -> usize {
        self.offsets.len() / 4 - 1
    }
    pub(super) fn members(&self, cell: usize) -> SegmentResult<&[[u8; 4]]> {
        if cell >= self.cells() {
            return Err(Invalid("invalid routing cell"));
        }
        self.postings
            .as_chunks::<4>()
            .0
            .get(self.offset(cell)..self.offset(cell + 1))
            .ok_or(Invalid("invalid routing cell bounds"))
    }
    pub(super) fn posting_range(&self, range: std::ops::Range<usize>) -> SegmentResult<&[[u8; 4]]> {
        self.postings
            .as_chunks::<4>()
            .0
            .get(range)
            .ok_or(Invalid("micro posting bounds"))
    }
    pub(super) fn validate(&self) -> SegmentResult<()> {
        if let Some(micro) = &self.micro {
            micro.validate()?;
        }

        let offsets = self.offsets.as_chunks::<4>().0;
        if self.offset(0) != 0
            || self.offset(offsets.len() - 1) != self.rows
            || offsets.windows(2).any(|pair| pair[0] > pair[1])
        {
            return Err(Invalid("navigation posting offsets"));
        }
        let mut seen = vec![false; self.rows];
        for bytes in self.postings.as_chunks::<4>().0 {
            let id = u32::from_be_bytes(*bytes) as usize;
            if id >= self.rows || std::mem::replace(&mut seen[id], true) {
                return Err(Invalid("invalid navigation posting permutation"));
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Entries {
    pub(super) rows: Vec<u32>,
    pub(super) centers: usize,
    pub(super) links: usize,
}

fn prototype_cost(query: &Sketch, prototype: &Sketch, inner_product: bool) -> u32 {
    #[cfg(test)]
    super::audit::center();
    super::navigation::sketch_cost(query, prototype, inner_product)
}

impl DenseField {
    pub(super) fn routed_entries(
        &self,
        rotated: &[f64],
        eligible: &RoaringBitmap,
        max_entries: usize,
        max_centers: usize,
        max_links: usize,
    ) -> SegmentResult<Entries> {
        let mut result = Entries::default();
        let Some(router) = &self.routing else {
            return Ok(result);
        };
        if max_entries == 0 || max_centers < 2 || max_links == 0 {
            return Ok(result);
        }
        let query = quantize(&project(rotated), router.scale);
        let centers = router.centers.as_chunks::<WIDTH>().0;
        let (m, k) = shape(router.rows);
        // Reserve enough evaluations to probe the winning coarse bucket.
        let count = m.min(max_centers - k.min(max_centers / 2));
        let mut parents: Vec<_> = centers[..count]
            .iter()
            .enumerate()
            .map(|(i, c)| (prototype_cost(&query, c, self.inner_product), i))
            .collect();
        parents.sort_unstable();
        result.centers = count;
        let mut cells = Vec::new();
        for (_, parent) in parents.into_iter().take(8) {
            for i in parent * k..(parent + 1) * k {
                if result.centers == max_centers {
                    break;
                }
                result.centers += 1;
                cells.push((
                    prototype_cost(&query, &centers[m + i], self.inner_product),
                    i,
                ));
            }
        }
        cells.sort_unstable();
        // Sparse masks may produce a rare group of nearby entries in one
        // cell. Broader masks use distinct cells for different approaches.
        let quota = if eligible.len() * 64 <= router.rows as u64 {
            8
        } else {
            2
        };
        for (_, cell) in cells {
            if result.rows.len() == max_entries || result.links == max_links {
                break;
            }
            let ids = router
                .postings
                .as_chunks::<4>()
                .0
                .get(router.offset(cell)..router.offset(cell + 1))
                .ok_or(Invalid("navigation posting offsets"))?;
            let mut accepted = 0;
            for bytes in ids.iter().take(max_links - result.links) {
                result.links += 1;
                let row = super::navigation::target(*bytes);
                if row as usize >= router.rows {
                    return Err(Invalid("out-of-bounds navigation entry"));
                }
                if eligible.contains(row) {
                    result.rows.push(row);
                    accepted += 1;
                    if accepted == quota || result.rows.len() == max_entries {
                        break;
                    }
                }
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_trailer_checks_lengths_scale_and_permutation() {
        for n in [1, 16, 96, 97, 257] {
            let mut encoded = 1_f64.to_be_bytes().to_vec();
            let points: Vec<_> = (0..n).map(|id| [id as u8; WIDTH]).collect();
            let order: Vec<_> = (0..n as u32).collect();
            encode_router(&points, &order, &mut encoded);
            let bytes = Bytes::from(encoded);
            assert_eq!(bytes.len(), Routing::encoded_size(n).unwrap());
            Routing::open(n, bytes.clone()).unwrap().validate().unwrap();
            assert!(Routing::open(n, bytes.slice(1..)).is_err());
            for scale in [0., -1., f64::INFINITY, f64::NAN] {
                let mut bad = bytes.to_vec();
                bad[..8].copy_from_slice(&scale.to_be_bytes());
                assert!(Routing::open(n, bad.into()).is_err());
            }
            let mut bad = bytes.to_vec();
            let last = bad.len() - 4;
            bad[last..].copy_from_slice(&(n as u32).to_be_bytes());
            assert!(Routing::open(n, bad.into()).unwrap().validate().is_err());
            let (m, k) = shape(n);
            let offset_start = 8 + (m + m * k) * WIDTH;
            let reject_offsets = |entries: &[(usize, u32)]| {
                let mut bad = bytes.to_vec();
                for &(index, word) in entries {
                    let at = offset_start + 4 * index;
                    bad[at..at + 4].copy_from_slice(&word.to_be_bytes());
                }
                assert!(Routing::open(n, bad.into()).unwrap().validate().is_err());
            };
            reject_offsets(&[(0, 1)]);
            reject_offsets(&[(m * k, n as u32 - 1)]);
            reject_offsets(&[(m * k, u32::MAX)]);
            if m * k >= 3 {
                reject_offsets(&[(1, 2), (2, 1)]);
            }
            if n >= 2 {
                let mut duplicate = bytes.to_vec();
                duplicate.copy_within(last - 4..last, last);
                assert!(
                    Routing::open(n, duplicate.into())
                        .unwrap()
                        .validate()
                        .is_err()
                );
            }
        }
    }
}
