//! Geometric near-neighbor refinement and bounded filtered entry routing.
//! Both construction and routing use a uniform 8-bit projection of the field's
//! rotated Euclidean space. Search distances still use the full RaBitQ codes.
use super::{DEGREE, routing::encode_router};
use crate::{SegmentError::Invalid, SegmentResult};

pub(super) const WIDTH: usize = 64;
const MAX_LEAF: usize = 64;
pub(super) type Sketch = [u8; WIDTH];

pub(super) fn project(rotated: &[f64]) -> [f64; WIDTH] {
    let mut out = [0.; WIDTH];
    for (i, slot) in out.iter_mut().enumerate().take(rotated.len()) {
        *slot = rotated[(i * 2017) & (rotated.len() - 1)];
    }
    out
}
pub(super) fn quantize(point: &[f64; WIDTH], scale: f64) -> Sketch {
    point.map(|x| ((x / scale).round().clamp(-127., 127.) + 128.) as u8)
}

pub(super) fn distance(a: &Sketch, b: &Sketch) -> u32 {
    a.iter()
        .zip(b)
        .map(|(&x, &y)| {
            let d = i32::from(x) - i32::from(y);
            (d * d) as u32
        })
        .sum()
}
pub(super) fn target(bytes: [u8; 4]) -> u32 {
    #[cfg(test)]
    super::audit::edge();
    u32::from_be_bytes(bytes)
}

pub(super) fn sketch_cost(a: &Sketch, b: &Sketch, inner_product: bool) -> u32 {
    if !inner_product {
        return distance(a, b);
    }
    let product: i32 = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| (i32::from(x) - 128) * (i32::from(y) - 128))
        .sum();
    (64 * 128 * 128 - product) as u32
}
fn mix(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}
fn leaves(n: usize) -> usize {
    n.div_ceil(MAX_LEAF).next_power_of_two()
}

struct Tree {
    leaves: usize,
    order: Vec<u32>,
    leaf_of: Vec<(usize, usize)>,
}
impl Tree {
    fn build(points: &[Sketch], seed: u64) -> Self {
        let n = points.len();
        let mut tree = Self {
            leaves: leaves(n),
            order: (0..n as u32).collect(),
            leaf_of: vec![(0, 0); n],
        };
        let mut keys = vec![0i32; n];
        tree.divide(0, 0, n, points, &mut keys, seed);
        tree
    }
    fn divide(
        &mut self,
        idx: usize,
        start: usize,
        end: usize,
        points: &[Sketch],
        keys: &mut [i32],
        seed: u64,
    ) {
        let rows = &mut self.order[start..end];
        if idx >= self.leaves - 1 {
            for &id in &*rows {
                self.leaf_of[id as usize] = (start, end);
            }
            return;
        }
        // Approximate a principal split with a farthest pair from a bounded
        // random sample. A median partition keeps posting work bounded even on
        // identical vectors; row ID makes all ties deterministic.
        let mut state = mix(seed ^ idx as u64);
        let mut sample = [0u32; 24];
        for id in &mut sample {
            state = mix(state.wrapping_add(1));
            *id = rows[(state % rows.len() as u64) as usize];
        }
        let farthest = |from: u32| {
            sample
                .iter()
                .copied()
                .max_by_key(|&other| distance(&points[from as usize], &points[other as usize]))
                .unwrap_or(from)
        };
        let a = farthest(sample[0]);
        let b = farthest(a);
        for &id in &*rows {
            let v = &points[id as usize];
            keys[id as usize] =
                distance(v, &points[a as usize]) as i32 - distance(v, &points[b as usize]) as i32;
        }
        let mid = rows.len() / 2;
        rows.select_nth_unstable_by_key(mid, |&id| (keys[id as usize], id));
        self.divide(idx * 2 + 1, start, start + mid, points, keys, seed);
        self.divide(idx * 2 + 2, start + mid, end, points, keys, seed);
    }
    fn members(&self, id: usize) -> &[u32] {
        let (start, end) = self.leaf_of[id];
        &self.order[start..end]
    }
}

/// A bidirectional balanced tree over the spatial partition provides at
/// most three connectivity edges per row and logarithmic hop diameter.
fn connect(order: &[u32], parent: Option<u32>, links: &mut [[u32; 3]]) {
    let Some((&row, right)) = order.get(order.len() / 2..).and_then(|x| x.split_first()) else {
        return;
    };
    let left = &order[..order.len() / 2];
    let child = |rows: &[u32]| rows.get(rows.len() / 2).copied().unwrap_or(row);
    links[row as usize] = [parent.unwrap_or(row), child(left), child(right)];
    connect(left, Some(row), links);
    connect(right, Some(row), links);
}

fn prune(
    row: u32,
    points: &[Sketch],
    candidates: &mut Vec<(u32, u32)>,
    spine: [u32; 3],
    inner_product: bool,
) -> [u32; DEGREE] {
    candidates.sort_unstable();
    candidates.dedup();
    let mut out = [row; DEGREE];
    let mut used = 0;
    for id in spine {
        if id != row && !out[..used].contains(&id) {
            out[used] = id;
            used += 1;
        }
    }
    let backbone = used;
    for &(cost, id) in candidates.iter().take(64) {
        if used == DEGREE {
            break;
        }
        if id == row || out[..used].contains(&id) {
            continue;
        }
        // Squared-distance alpha pruning. Preserve distinct approach
        // directions while allowing several very close neighbors.
        if out[backbone..used].iter().all(|&w| {
            sketch_cost(&points[w as usize], &points[id as usize], inner_product) * 5 >= cost * 4
        }) {
            out[used] = id;
            used += 1;
        }
    }
    // Saturate the row with the nearest remaining candidates.
    for &(_, id) in &*candidates {
        if used == DEGREE {
            break;
        }
        if id != row && !out[..used].contains(&id) {
            out[used] = id;
            used += 1;
        }
    }
    out
}

pub(super) struct Builder {
    projected: Vec<[f64; WIDTH]>,
    peak: f64,
}
impl Builder {
    pub(super) fn new(rows: usize) -> Self {
        Self {
            projected: Vec::with_capacity(rows),
            peak: 0.,
        }
    }
    pub(super) fn push(&mut self, rotated: &[f64]) {
        let p = project(rotated);
        self.peak = self
            .peak
            .max(p.iter().fold(0_f64, |peak, x| peak.max(x.abs())));
        self.projected.push(p);
    }
    pub(super) fn finish(self, output: &mut Vec<u8>) -> SegmentResult<()> {
        self.finish_metric(output, false)
    }
    pub(super) fn finish_metric(
        self,
        output: &mut Vec<u8>,
        inner_product: bool,
    ) -> SegmentResult<()> {
        let n = self.projected.len();
        if n == 0 {
            return Ok(());
        }
        let scale = if self.peak == 0. {
            1.
        } else {
            self.peak / 127.
        };
        if !scale.is_finite() || scale <= 0. {
            return Err(Invalid("navigation coordinate scale"));
        }
        let points = self
            .projected
            .into_iter()
            .map(|point| quantize(&point, scale))
            .collect::<Vec<_>>();
        let spatial = Tree::build(&points, 0x9a73_ac88);
        let alternate = Tree::build(&points, 0x5a35_b120);
        let mut spine = vec![[0; 3]; n];
        connect(&spatial.order, None, &mut spine);
        let mut candidates = Vec::with_capacity(2 * DEGREE * DEGREE);
        let mut initial = Vec::with_capacity(n);
        for (row, p) in points.iter().enumerate() {
            candidates.clear();
            for &id in spatial.members(row).iter().chain(alternate.members(row)) {
                candidates.push((sketch_cost(p, &points[id as usize], inner_product), id));
            }
            initial.push(prune(
                row as u32,
                &points,
                &mut candidates,
                spine[row],
                inner_product,
            ));
        }
        // One NN-descent refinement tests neighbors of neighbors from both
        // spatial partitions. Geometric distances rank candidates; physical
        // row IDs break ties. Connectivity is built before ACL filtering.
        let mut visited = vec![u32::MAX; n];
        for (row, p) in points.iter().enumerate() {
            candidates.clear();
            for &near in &initial[row] {
                for &id in std::iter::once(&near).chain(&initial[near as usize]) {
                    if visited[id as usize] != row as u32 {
                        visited[id as usize] = row as u32;
                        candidates.push((sketch_cost(p, &points[id as usize], inner_product), id));
                    }
                }
            }
            for id in prune(
                row as u32,
                &points,
                &mut candidates,
                spine[row],
                inner_product,
            ) {
                output.extend(id.to_be_bytes());
            }
        }
        output.extend(scale.to_be_bytes());
        encode_router(&points, &spatial.order, output);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    fn encode(n: usize) -> Vec<u8> {
        let mut builder = Builder::new(n);
        for row in 0..n {
            // Deliberately permute physical row order relative to geometry.
            let position = ((row * 37) % 257) as f64 - 128.;
            builder.push(&[position; 8]);
        }
        let mut bytes = Vec::new();
        builder.finish(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn graph_retains_near_neighbors_and_short_multiscale_paths() {
        assert!(encode(0).is_empty());
        let n = 257;
        let bytes = encode(n);
        let graph = bytes[..n * DEGREE * 4].as_chunks::<{ DEGREE * 4 }>().0;
        let neighbors = |row: usize| {
            graph[row]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| u32::from_be_bytes(*b) as usize)
        };
        let near = (0..n)
            .filter(|&row| neighbors(row).any(|id| ((id * 37) % n).abs_diff((row * 37) % n) == 1))
            .count();
        assert!(near > n * 95 / 100);
        // The directed graph remains navigable across all partitions.
        for start in [0, 31, 127, n - 1] {
            let mut hops = vec![usize::MAX; n];
            hops[start] = 0;
            let mut queue = VecDeque::from([start]);
            while let Some(row) = queue.pop_front() {
                for id in neighbors(row) {
                    if hops[id] == usize::MAX {
                        hops[id] = hops[row] + 1;
                        queue.push_back(id);
                    }
                }
            }
            assert!(hops.into_iter().all(|h| h <= 2 * n.ilog2() as usize));
        }
    }
}
