use crate::{
    format::*,
    writer::{edge_key, target},
};
use SegmentError::{Checksum, Invalid};
use ontobase_traits::{
    Bytes, Confidence, EncodedValue, FactHandle, FactId, FactKind, FactRecord, LocalOrdinal,
    NodeId, PolicyTagSet, PredId, PropsRef, RoaringBitmap, SegmentId, TenantId, TimestampNs,
    TrustTier, UnifiedSegment, ValidInterval,
};
use std::{ops::Range, sync::Arc};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    Out,
    In,
}
impl Direction {
    fn sections(self) -> (usize, usize) {
        match self {
            Self::Out => (OUT_ROWS, OUT_ARCS),
            Self::In => (IN_ROWS, IN_ARCS),
        }
    }
}

fn node_id(bytes: &[u8], pos: usize) -> SegmentResult<NodeId> {
    NodeId::from_be_bytes(fixed(bytes, pos)?).map_err(|_| Invalid("node ID"))
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> SegmentResult<&'a [u8]> {
    let (part, remaining) = bytes
        .split_at_checked(n)
        .ok_or(Invalid("truncated policy record"))?;
    *bytes = remaining;
    Ok(part)
}
fn take_len(bytes: &mut &[u8]) -> SegmentResult<usize> {
    Ok(u32::from_be_bytes(fixed(take(bytes, 4)?, 0)?) as usize)
}
fn text(bytes: &mut &[u8]) -> SegmentResult<Arc<str>> {
    let n = take_len(bytes)?;
    Ok(std::str::from_utf8(take(bytes, n)?)
        .map_err(|_| Invalid("policy UTF-8"))?
        .into())
}
fn policy(mut bytes: &[u8]) -> SegmentResult<(Arc<str>, Arc<PolicyTagSet>)> {
    let namespace = text(&mut bytes)?;
    let count = take_len(&mut bytes)?;
    let mut tags = PolicyTagSet::new();
    for _ in 0..count {
        let tag = text(&mut bytes)?;
        if tags.last().is_some_and(|p| p >= &tag) {
            return Err(Invalid("unordered policy tags"));
        }
        tags.insert(tag);
    }
    if !bytes.is_empty() {
        return Err(Invalid("trailing policy bytes"));
    }
    Ok((namespace, Arc::new(tags)))
}

/// Borrow the mapped bytes. Opening validates the header and directory but
/// never hashes or materializes node, CSR or modality payloads.
pub struct SegmentReader<'a> {
    id: SegmentId,
    contents: &'a Bytes,
    layout: Layout<'a>,
}

/// Zero-copy views of the two fixed-width sections used for plan costing.
/// The parent OSEG directory is validated once when the snapshot is pinned.
pub(crate) struct DegreeSynopsis {
    nodes: Bytes,
    degrees: Bytes,
}
impl DegreeSynopsis {
    pub fn degree(&self, node: NodeId, direction: Direction) -> SegmentResult<u64> {
        let Ok(index) = self
            .nodes
            .as_chunks::<8>()
            .0
            .binary_search(&node.to_be_bytes())
        else {
            return Ok(0);
        };
        let offset = index.checked_mul(16).ok_or(SegmentError::TooLarge)?;
        let column = if direction == Direction::Out { 0 } else { 8 };
        Ok(u64::from_be_bytes(fixed(&self.degrees, offset + column)?))
    }
}
/// Live node/Passage ordinals belonging to one immutable content address.
#[derive(Debug, Clone)]
pub struct SegmentAliveBitmap {
    segment: SegmentId,
    bits: RoaringBitmap,
}
impl SegmentAliveBitmap {
    pub fn segment_id(&self) -> SegmentId {
        self.segment
    }
    pub fn contains(&self, segment: SegmentId, ordinal: LocalOrdinal) -> bool {
        segment == self.segment && self.bits.contains(ordinal.0)
    }
    pub fn ordinals(&self) -> &RoaringBitmap {
        &self.bits
    }
}
impl<'a> SegmentReader<'a> {
    pub fn open(segment: &'a UnifiedSegment) -> SegmentResult<Self> {
        Self::from_layout(layout(&segment.contents, false)?, segment)
    }
    fn from_layout(layout: Layout<'a>, segment: &'a UnifiedSegment) -> SegmentResult<Self> {
        if layout.header.node_count != segment.node_count {
            return Err(Invalid("catalog node count"));
        }
        Ok(Self {
            id: segment.id,
            contents: &segment.contents,
            layout,
        })
    }
    pub fn header(&self) -> SegmentHeader {
        self.layout.header
    }
    pub(crate) fn degree_synopsis(&self) -> DegreeSynopsis {
        DegreeSynopsis {
            nodes: self.contents.slice_ref(self.layout.section(NODES).data),
            degrees: self.contents.slice_ref(self.layout.section(DEGREES).data),
        }
    }
    /// Return a shared, bounded section from an advertised modality. Opaque
    /// blocks on a Sprint 3 graph-only segment are never interpreted as a modality.
    pub fn extension(&self, kind: u32) -> Option<ExtensionBlock> {
        if self.layout.header.capabilities & capability(kind)? == 0 {
            return None;
        }
        let entries = &self.layout.extensions;
        let pos = entries
            .binary_search_by_key(&kind, |entry| entry.kind)
            .ok()?;
        let entry = &entries[pos];
        Some(ExtensionBlock {
            kind,
            count: entry.count,
            bytes: self.contents.slice(entry.range.clone()),
        })
    }
    pub fn ordinal(&self, id: NodeId) -> SegmentResult<Option<LocalOrdinal>> {
        Ok(self
            .layout
            .section(NODES)
            .data
            .as_chunks::<8>()
            .0
            .binary_search(&id.to_be_bytes())
            .ok()
            .map(|i| LocalOrdinal(i as u32)))
    }
    pub fn node(&self, ordinal: LocalOrdinal) -> SegmentResult<NodeId> {
        node_id(self.layout.section(NODES).record(ordinal.0 as usize, 8)?, 0)
    }
    fn endpoint(&self, code: u32) -> SegmentResult<NodeId> {
        let (kind, index) = if code & CROSS == 0 {
            (NODES, code)
        } else {
            (EXTERNAL, code & !CROSS)
        };
        node_id(self.layout.section(kind).record(index as usize, 8)?, 0)
    }
    pub fn is_alive(&self, ordinal: LocalOrdinal) -> SegmentResult<bool> {
        if ordinal.0 >= self.layout.header.node_count {
            return Err(Invalid("node ordinal"));
        }
        let bits = self.layout.section(ALIVE).data;
        Ok(bits[ordinal.0 as usize / 8] & (1 << (ordinal.0 % 8)) != 0)
    }
    pub fn alive_bitmap(&self) -> SegmentResult<SegmentAliveBitmap> {
        let mut alive = RoaringBitmap::new();
        for ord in 0..self.layout.header.node_count {
            if self.is_alive(LocalOrdinal(ord))? {
                alive.insert(ord);
            }
        }
        Ok(SegmentAliveBitmap {
            segment: self.id,
            bits: alive,
        })
    }
    pub fn degree(&self, ordinal: LocalOrdinal, dir: Direction) -> SegmentResult<u64> {
        let row = self
            .layout
            .section(DEGREES)
            .record(ordinal.0 as usize, 16)?;
        Ok(u64::from_be_bytes(fixed(
            row,
            if dir == Direction::Out { 0 } else { 8 },
        )?))
    }
    fn row(&self, ordinal: LocalOrdinal, dir: Direction) -> SegmentResult<Range<usize>> {
        if ordinal.0 >= self.layout.header.node_count {
            return Err(Invalid("row ordinal"));
        }
        let (rows, arcs) = dir.sections();
        let offsets = self.layout.section(rows);
        let i = ordinal.0 as usize;
        let start = usize64(offsets.record(i, 8)?, 0)?;
        let end = usize64(offsets.record(i + 1, 8)?, 0)?;
        if start > end || end > self.layout.section(arcs).count {
            return Err(Invalid("CSR row offsets"));
        }
        Ok(start..end)
    }
    fn fact(&self, index: usize) -> SegmentResult<FactRecord> {
        let b = self.layout.section(EDGES).record(index, EDGE_WIDTH)?;
        let subject = node_id(b, 0)?;
        let object = node_id(b, 8)?;
        let kind = match b[20] {
            0 => FactKind::Stated,
            1 => FactKind::Inferred,
            _ => return Err(Invalid("fact kind")),
        };
        let trust = match b[21] {
            0 => TrustTier::SystemVerified,
            1 => TrustTier::UserDirect,
            2 => TrustTier::ExternalUntrusted,
            _ => return Err(Invalid("trust tier")),
        };
        let confidence = Confidence::from_bits(u16::from_be_bytes(fixed(b, 22)?))
            .map_err(|_| Invalid("confidence"))?;
        let id = FactId::from_be_bytes(fixed(b, 24)?).map_err(|_| Invalid("fact ID"))?;
        let start = i64::from_be_bytes(fixed(b, 32)?);
        let end = i64::from_be_bytes(fixed(b, 40)?);
        let props = u64::from_be_bytes(fixed(b, 48)?);
        let offset = usize64(b, 56)?;
        let len = u32::from_be_bytes(fixed(b, 64)?) as usize;
        let tenant = TenantId(u16::from_be_bytes(fixed(b, 68)?));
        if tenant != self.layout.header.tenant {
            return Err(Invalid("foreign tenant in metadata"));
        }
        let flags = u16::from_be_bytes(fixed(b, 70)?);
        if flags & !3 != 0 || (flags & 1 == 0 && end != 0) || (flags & 2 == 0 && props != 0) {
            return Err(Invalid("metadata flags"));
        }
        let valid = ValidInterval::new(
            TimestampNs(start),
            (flags & 1 != 0).then_some(TimestampNs(end)),
        )
        .map_err(|_| Invalid("valid interval"))?;
        let fields = self
            .layout
            .section(POLICIES)
            .data
            .get(offset..)
            .and_then(|rest| rest.get(..len))
            .ok_or(Invalid("policy reference"))?;
        let (namespace, policy_tags) = policy(fields)?;
        Ok(FactRecord {
            subject,
            predicate: PredId::from_be_bytes(fixed(b, 16)?),
            object: EncodedValue::node(object),
            handle: FactHandle {
                id,
                tenant,
                namespace,
                kind,
                trust,
                policy_tags,
            },
            valid,
            confidence,
            props_ref: (flags & 2 != 0).then_some(PropsRef(props)),
        })
    }
    fn arc(
        &self,
        owner: NodeId,
        dir: Direction,
        index: usize,
    ) -> SegmentResult<(usize, FactRecord)> {
        let (_, arcs) = dir.sections();
        let b = self.layout.section(arcs).record(index, ARC_WIDTH)?;
        let neighbor = self.endpoint(u32::from_be_bytes(fixed(b, 4)?))?;
        let meta = usize64(b, 16)?;
        let f = self.fact(meta)?;
        let (s, o) = match dir {
            Direction::Out => (owner, neighbor),
            Direction::In => (neighbor, owner),
        };
        if f.subject != s
            || f.object != EncodedValue::node(o)
            || f.predicate.to_be_bytes() != b[..4]
            || descending_start(f.valid.start().0).to_be_bytes() != b[8..16]
        {
            return Err(Invalid("CSR disagrees with edge metadata"));
        }
        Ok((meta, f))
    }
    /// Decode only the requested adjacency list, retaining original S/P/O
    /// orientation for incoming edges. Each item validates referenced offsets.
    pub fn neighbors(
        &self,
        ordinal: LocalOrdinal,
        dir: Direction,
    ) -> SegmentResult<impl ExactSizeIterator<Item = SegmentResult<FactRecord>> + '_> {
        let owner = self.node(ordinal)?;
        Ok(self
            .row(ordinal, dir)?
            .map(move |i| self.arc(owner, dir, i).map(|(_, f)| f)))
    }

    fn check_nodes(&self) -> SegmentResult<()> {
        for kind in [NODES, EXTERNAL] {
            let mut previous = None;
            for bytes in self.layout.section(kind).data.as_chunks::<8>().0 {
                let id = node_id(bytes, 0)?;
                if previous.is_some_and(|p| p >= id)
                    || (kind == EXTERNAL && self.ordinal(id)?.is_some())
                {
                    return Err(Invalid("unsorted, duplicate or aliased node"));
                }
                previous = Some(id);
            }
        }
        let rem = self.layout.header.node_count % 8;
        if rem != 0
            && self
                .layout
                .section(ALIVE)
                .data
                .last()
                .is_some_and(|last| last >> rem != 0)
        {
            return Err(Invalid("alive bitmap padding"));
        }
        Ok(())
    }
}

/// Authenticate all payload bytes and validate graph invariants on import or
/// explicit verification, before trusting the directory certificate on reopen.
pub fn verify(segment: &UnifiedSegment) -> SegmentResult<()> {
    if content_id(segment.node_count, &segment.contents) != segment.id {
        return Err(Checksum("content address"));
    }
    let reader = SegmentReader::from_layout(layout(&segment.contents, true)?, segment)?;
    reader.check_nodes()?;
    if reader.header().capabilities != GRAPH {
        crate::search_fields::validate(segment, &reader)
            .map_err(|e| SegmentError::Search(Box::new(e)))?;
    }
    let count = reader.layout.section(EDGES).count;
    let mut coverage = vec![0u8; count];
    for (dir, bit) in [(Direction::Out, 1), (Direction::In, 2)] {
        let mut consumed = 0;
        let (offsets, arcs) = dir.sections();
        if usize64(reader.layout.section(offsets).record(0, 8)?, 0)? != 0 {
            return Err(Invalid("first CSR offset"));
        }
        let arcs = reader.layout.section(arcs);
        for owner in 0..segment.node_count {
            let ord = LocalOrdinal(owner);
            let range = reader.row(ord, dir)?;
            if range.start != consumed || reader.degree(ord, dir)? != range.len() as u64 {
                return Err(Invalid("CSR degree or row discontinuity"));
            }
            consumed = range.end;
            let owner_node = reader.node(ord)?;
            let mut previous = None;
            for i in range {
                let bytes = arcs.record(i, ARC_WIDTH)?;
                if previous.is_some_and(|p| p >= bytes) {
                    return Err(Invalid("CSR neighbor order"));
                }
                previous = Some(bytes);
                let (meta, _) = reader.arc(owner_node, dir, i)?;
                if coverage[meta] & bit != 0 {
                    return Err(Invalid("duplicate CSR projection"));
                }
                coverage[meta] |= bit;
            }
        }
        if consumed != arcs.count {
            return Err(Invalid("unreachable CSR slots"));
        }
    }
    let mut previous = None;
    for (i, seen) in coverage.into_iter().enumerate() {
        let f = reader.fact(i)?;
        let object = target(&f)?;
        let key = edge_key(&f, object);
        if previous.is_some_and(|p| p >= key) {
            return Err(Invalid("edge metadata order or duplicate interval"));
        }
        previous = Some(key);
        let expected = u8::from(reader.ordinal(f.subject)?.is_some())
            | u8::from(reader.ordinal(object)?.is_some()) << 1;
        if expected == 0 || expected != seen {
            return Err(Invalid("incomplete bidirectional adjacency"));
        }
    }
    Ok(())
}
