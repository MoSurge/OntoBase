//! Cross-file invariants when publishing a new immutable graph baseline.
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashSet},
};

use crate::{format::*, writer::EdgeKey};
use ontobase_traits::{NodeId, PredId, UnifiedSegment};

/// Merge already sorted streams. The heap stores only one key per input
/// section, even if a manifest describes millions of edges.
fn merge<K: Copy + Ord>(
    layouts: &[Layout<'_>],
    kinds: &[usize],
    key: impl Fn(Section<'_>, usize) -> SegmentResult<K>,
    mut visit: impl FnMut(K, usize, usize, usize) -> SegmentResult<()>,
) -> SegmentResult<()> {
    let mut heap = BinaryHeap::new();
    for (file, layout) in layouts.iter().enumerate() {
        for &kind in kinds {
            let section = layout.section(kind);
            if section.count > 0 {
                heap.push(Reverse((key(section, 0)?, file, kind, 0)));
            }
        }
    }
    while let Some(Reverse((item, file, kind, row))) = heap.pop() {
        visit(item, file, kind, row)?;
        let section = layouts[file].section(kind);
        let next = row + 1;
        if next < section.count {
            let following = key(section, next)?;
            if following <= item {
                return Err(SegmentError::Invalid("unordered segment input"));
            }
            heap.push(Reverse((following, file, kind, next)));
        }
    }
    Ok(())
}

fn nodes(layouts: &[Layout<'_>]) -> SegmentResult<()> {
    let mut previous = None;
    let mut owner_alive = None;
    merge(
        layouts,
        &[NODES, EXTERNAL],
        |s, i| fixed::<8>(s.record(i, 8)?, 0),
        |id, file, kind, i| {
            if previous != Some(id) {
                if previous.is_some() && owner_alive.is_none() {
                    return Err(SegmentError::Invalid("cross-segment endpoint has no owner"));
                }
                previous = Some(id);
                owner_alive = None;
            }
            if kind == NODES {
                let alive = layouts[file].section(ALIVE).data[i / 8] & (1 << (i % 8)) != 0;
                if owner_alive.is_some_and(|prior| prior != alive) {
                    return Err(SegmentError::Invalid("inconsistent node liveness"));
                }
                owner_alive = Some(alive);
            }
            Ok(())
        },
    )?;
    if previous.is_some() && owner_alive.is_none() {
        return Err(SegmentError::Invalid("cross-segment endpoint has no owner"));
    }
    Ok(())
}

fn identity(section: Section<'_>, row: usize) -> SegmentResult<EdgeKey> {
    let meta = section.record(row, EDGE_WIDTH)?;
    let node =
        |at| NodeId::from_be_bytes(fixed(meta, at)?).map_err(|_| SegmentError::Invalid("node ID"));
    Ok((
        meta[20],
        node(0)?,
        PredId::from_be_bytes(fixed(meta, 16)?),
        node(8)?,
        i64::from_be_bytes(fixed(meta, 32)?),
    ))
}

/// Compare logical metadata, resolving the segment-relative pointer into
/// its canonical policy bytes. Comparing the borrowed bytes avoids per-edge
/// allocations for namespace strings and policy tags.
#[derive(PartialEq, Eq)]
struct Metadata<'a> {
    body: &'a [u8],
    flags_and_tenant: &'a [u8],
    policy: &'a [u8],
}

fn metadata<'a>(layout: &Layout<'a>, row: usize) -> SegmentResult<Metadata<'a>> {
    let b = layout.section(EDGES).record(row, EDGE_WIDTH)?;
    let offset = usize64(b, 56)?;
    let len = u32::from_be_bytes(fixed(b, 64)?) as usize;
    let policy = layout
        .section(POLICIES)
        .data
        .get(offset..)
        .and_then(|t| t.get(..len))
        .ok_or(SegmentError::Invalid("policy reference"))?;
    Ok(Metadata {
        body: &b[..56],
        flags_and_tenant: &b[68..],
        policy,
    })
}

fn edges(layouts: &[Layout<'_>]) -> SegmentResult<()> {
    let mut prior = None;
    let mut orientations = 0u8;
    merge(layouts, &[EDGES], identity, |key, file, _, row| {
        let layout = &layouts[file];
        let record = metadata(layout, row)?;
        let local = layout.section(NODES).data.as_chunks::<8>().0;
        let projections = u8::from(local.binary_search(&key.1.to_be_bytes()).is_ok())
            | u8::from(local.binary_search(&key.3.to_be_bytes()).is_ok()) << 1;
        if projections == 0 {
            return Err(SegmentError::Invalid("edge without local endpoint"));
        }
        if let Some((prev_key, prev_record)) = &prior {
            if *prev_key == key {
                if *prev_record != record || (orientations & projections) != 0 {
                    return Err(SegmentError::Invalid(
                        "inconsistent or duplicate edge projection",
                    ));
                }
                orientations |= projections;
                return Ok(());
            }
            if orientations != 3 {
                return Err(SegmentError::Invalid(
                    "cross-segment edge lacks inverse projection",
                ));
            }
        }
        prior = Some((key, record));
        orientations = projections;
        Ok(())
    })?;
    if prior.is_some() && orientations != 3 {
        return Err(SegmentError::Invalid(
            "cross-segment edge lacks inverse projection",
        ));
    }
    Ok(())
}

/// Check a manifest's candidate set of individually verified OSEG files
/// before publishing it. Each global endpoint must exist, its owners agree
/// on liveness, and each logical edge has exactly one matching projection
/// in both directions with identical security, validity and fact metadata.
/// Full-file authentication and section-local CSR checks belong to [`verify`](crate::verify).
pub fn verify_graph_set(segments: &[UnifiedSegment]) -> SegmentResult<()> {
    let mut seen = HashSet::new();
    let mut tenant = None;
    let mut layouts = Vec::with_capacity(segments.len());
    for seg in segments {
        let l = layout(&seg.contents, false)?;
        if !seen.insert(seg.id)
            || seg.node_count != l.header.node_count
            || tenant.is_some_and(|t| t != l.header.tenant)
        {
            return Err(SegmentError::Invalid("incompatible segment in manifest"));
        }
        tenant = Some(l.header.tenant);
        layouts.push(l);
    }
    nodes(&layouts)?;
    edges(&layouts)
}
