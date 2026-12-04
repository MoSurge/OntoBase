//! Optional MUVERA full-dimensional routing means, over contiguous ranges of
//! the original posting permutation. Only one bounded group mean is live while sealing.
use super::{DEGREE, routing::Routing};
use crate::{
    SegmentError::{Invalid, TooLarge},
    SegmentResult,
    format::fixed,
};
use ontobase_traits::Bytes;
use std::ops::Range;

const HEADER: usize = 64;
const GROUP: usize = 48;
const MAGIC: &[u8; 8] = b"MVRT\0\0\0\x01";
struct Point {
    row: u32,
    sketch: [f64; 128],
    coordinate: f64,
}
fn separation(a: &[f64; 128], b: &[f64; 128]) -> f64 {
    a.iter().zip(b).map(|(a, b)| (a - b) * (a - b)).sum()
}
fn farthest(points: &[Point], origin: &[f64; 128]) -> [f64; 128] {
    let mut chosen = 0;
    let mut distance = -1.;
    for (i, point) in points.iter().enumerate() {
        let d = separation(origin, &point.sketch);
        if d > distance {
            distance = d;
            chosen = i;
        }
    }
    points[chosen].sketch
}
fn partition(points: &mut [Point], groups: &mut Vec<usize>) {
    if points.is_empty() {
        return;
    }
    if points.len() <= GROUP {
        groups.push(points.len());
        return;
    }
    let a = farthest(points, &points[points.len() / 2].sketch);
    let b = farthest(points, &a);
    for point in points.iter_mut() {
        point.coordinate = separation(&a, &point.sketch) - separation(&b, &point.sketch);
    }
    points.sort_unstable_by(|a, b| {
        a.coordinate
            .total_cmp(&b.coordinate)
            .then(a.row.cmp(&b.row))
    });
    let (left, right) = points.split_at_mut(points.len() / 2);
    partition(left, groups);
    partition(right, groups);
}

fn centered(planes: &[&[u8]; 4], axis: usize) -> f64 {
    let byte = axis / 8;
    let bit = axis % 8;
    let code = planes
        .iter()
        .enumerate()
        .fold(0u8, |n, (p, row)| n | (((row[byte] >> bit) & 1) << p));
    f64::from(code) * 2. - 15.
}

struct Source<'a> {
    codes: &'a [u8],
    rows: &'a [u8],
    dim: usize,
}
impl Source<'_> {
    fn planes(&self, row: u32) -> [&[u8]; 4] {
        let w = self.dim / 8;
        let i = row as usize * w * 4;
        std::array::from_fn(|p| &self.codes[i + p * w..i + (p + 1) * w])
    }
    fn factor(&self, row: u32) -> SegmentResult<f64> {
        Ok(f64::from_be_bytes(fixed(
            self.rows,
            row as usize * 64 + 24,
        )?))
    }
    fn point(&self, row: u32) -> SegmentResult<Point> {
        let planes = self.planes(row);
        let factor = self.factor(row)?;
        let sketch =
            std::array::from_fn(|i| centered(&planes, (i * 2017) & (self.dim - 1)) * factor);
        Ok(Point {
            row,
            sketch,
            coordinate: 0.,
        })
    }
    fn encode_mean(
        &self,
        points: &[Point],
        first: usize,
        mean: &mut [f64],
        out: &mut Vec<u8>,
    ) -> SegmentResult<()> {
        mean.fill(0.);
        for point in points {
            let factor = self.factor(point.row)?;
            let [a, b, c, d] = self.planes(point.row);
            for (i, group) in mean.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                let (a, b, c, d) = (a[i], b[i], c[i], d[i]);
                for (j, x) in group.iter_mut().enumerate() {
                    let y = ((a >> j) & 1)
                        | (((b >> j) & 1) << 1)
                        | (((c >> j) & 1) << 2)
                        | (((d >> j) & 1) << 3);
                    *x += (2. * f64::from(y) - 15.) * factor;
                }
            }
        }
        let peak = mean.iter().fold(0f64, |m, &x| m.max(x.abs()));
        let scale = peak / 127. / points.len() as f64;
        if !scale.is_finite() {
            return Err(Invalid("nonfinite micro centroid"));
        }
        let at = out.len();
        out.extend((first as u32).to_be_bytes());
        out.extend((points.len() as u32).to_be_bytes());
        out.extend(scale.to_be_bytes());
        out.resize(at + HEADER, 0);
        if peak == 0. {
            out.resize(out.len() + mean.len(), 0);
        } else {
            out.extend(
                mean.iter()
                    .map(|&x| ((x / peak * 127.).round() as i8) as u8),
            );
        }
        Ok(())
    }
}

pub(super) fn append(
    nav: &mut Vec<u8>,
    start: usize,
    n: usize,
    index_dim: usize,
    rows: &[u8],
    codes: &[u8],
) -> SegmentResult<()> {
    let dim = index_dim.next_power_of_two();
    if n.checked_mul(64) != Some(rows.len()) || n.checked_mul(dim / 2) != Some(codes.len()) {
        return Err(Invalid("micro source length"));
    }
    let source = Source { codes, rows, dim };
    let end = nav.len();
    let first = start
        .checked_add(n.checked_mul(DEGREE * 4).ok_or(TooLarge)?)
        .ok_or(TooLarge)?;
    let old = Routing::open(
        n,
        Bytes::copy_from_slice(
            nav.get(first..)
                .ok_or(Invalid("missing routing directory"))?,
        ),
    )?;
    let posting_base = end.checked_sub(n * 4).ok_or(TooLarge)?;
    nav.resize(end.checked_next_multiple_of(64).ok_or(TooLarge)?, 0);
    let header = nav.len();
    nav.extend(MAGIC);
    nav.extend((n as u32).to_be_bytes());
    nav.extend((dim as u32).to_be_bytes());
    nav.extend((GROUP as u32).to_be_bytes());
    nav.resize(header + HEADER, 0);
    let mut next = 0;
    let mut centers = 0u32;
    let mut mean = vec![0.; dim];
    for cell in 0..old.cells() {
        let mut points = old
            .members(cell)?
            .iter()
            .map(|&id| source.point(u32::from_be_bytes(id)))
            .collect::<SegmentResult<Vec<_>>>()?;
        let mut sizes = Vec::new();
        partition(&mut points, &mut sizes);
        let mut left = points.as_slice();
        for size in sizes {
            let (group, rest) = left.split_at(size);
            left = rest;
            source.encode_mean(group, next, &mut mean, nav)?;
            for pt in group {
                let offset = posting_base + next * 4;
                nav[offset..offset + 4].copy_from_slice(&pt.row.to_be_bytes());
                next += 1;
            }
            centers += 1;
        }
    }
    nav[header + 20..header + 24].copy_from_slice(&centers.to_be_bytes());
    Ok(())
}

pub(super) struct MicroRouter {
    bytes: Bytes,
    dim: usize,
    rows: usize,
    count: usize,
}
impl MicroRouter {
    pub(super) fn open(bytes: Bytes, rows: usize, index: usize) -> SegmentResult<Self> {
        let dim = index.next_power_of_two();
        let read = |o| Ok::<_, crate::SegmentError>(u32::from_be_bytes(fixed(&bytes, o)?) as usize);
        let count = read(20)?;
        if bytes.get(..8) != Some(MAGIC)
            || read(8)? != rows
            || read(12)? != dim
            || read(16)? != GROUP
            || count == 0
            || count > rows
            || count
                .checked_mul(HEADER + dim)
                .and_then(|n| n.checked_add(HEADER))
                != Some(bytes.len())
            || bytes[24..HEADER].iter().any(|&x| x != 0)
        {
            return Err(Invalid("invalid micro router header or length"));
        }
        Ok(Self {
            bytes,
            dim,
            rows,
            count,
        })
    }
    pub(super) fn len(&self) -> usize {
        self.count
    }
    fn record(&self, i: usize) -> SegmentResult<&[u8]> {
        if i >= self.count {
            return Err(Invalid("invalid micro centroid ordinal"));
        }
        let stride = self.dim + HEADER;
        let start = HEADER + i * stride;
        Ok(&self.bytes[start..start + stride])
    }
    pub(super) fn range(&self, i: usize) -> SegmentResult<Range<usize>> {
        let h = self.record(i)?;
        let a = u32::from_be_bytes(fixed(h, 0)?) as usize;
        let n = u32::from_be_bytes(fixed(h, 4)?) as usize;
        let end = a.checked_add(n).ok_or(TooLarge)?;
        if !(1..=GROUP).contains(&n) || end > self.rows {
            return Err(Invalid("micro posting range"));
        }
        Ok(a..end)
    }
    pub(super) fn validate(&self) -> SegmentResult<()> {
        let mut next = 0;
        for i in 0..self.count {
            let r = self.range(i)?;
            let record = self.record(i)?;
            let scale = f64::from_be_bytes(fixed(record, 8)?);
            if r.start != next
                || !scale.is_finite()
                || scale.is_sign_negative()
                || record[16..HEADER].iter().any(|&x| x != 0)
                || record[HEADER..].contains(&128)
                || (scale == 0. && record[HEADER..].iter().any(|&x| x != 0))
                || (scale > 0. && !record[HEADER..].iter().any(|&x| x == 127 || x == 129))
            {
                return Err(Invalid("invalid micro centroid or posting coverage"));
            }
            next = r.end;
        }
        if next != self.rows {
            return Err(Invalid("incomplete micro posting coverage"));
        }
        Ok(())
    }
    pub(super) fn score(&self, i: usize, q: &[f64]) -> SegmentResult<f64> {
        let rec = self.record(i)?;
        let scale = f64::from_be_bytes(fixed(rec, 8)?);
        if !scale.is_finite() || scale < 0. || q.len() != self.dim {
            return Err(Invalid("invalid micro centroid scale or query dimension"));
        }
        #[cfg(test)]
        super::audit::center();
        let mut acc = [0.; 8];
        for (coords, weights) in q
            .as_chunks::<8>()
            .0
            .iter()
            .zip(rec[HEADER..].as_chunks::<8>().0)
        {
            for j in 0..8 {
                acc[j] += coords[j] * f64::from(weights[j] as i8);
            }
        }
        let score = acc.into_iter().sum::<f64>() * scale;
        if !score.is_finite() {
            return Err(Invalid("nonfinite micro centroid score"));
        }
        Ok(score)
    }
}

#[cfg(test)]
mod tests;
