use std::ops::Range;

use ontobase_traits::{Bytes, SegmentId, TenantId};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SegmentError {
    #[error("invalid OSEG: {0}")]
    Invalid(&'static str),
    #[error("segment size exceeds representable limit")]
    TooLarge,
    #[error("BLAKE3 integrity check failed for {0}")]
    Checksum(&'static str),
    #[error("invalid OSEG search blocks: {0}")]
    Search(#[source] Box<ontobase_traits::Error>),
}
pub type SegmentResult<T> = Result<T, SegmentError>;
use SegmentError::{Checksum, Invalid, TooLarge};

const HEADER: usize = 64;
const ENTRY: usize = 64;
const VERSION: u16 = 1;
pub(crate) const GRAPH: u32 = 0x03;
const VECTOR: u32 = 0x04;
pub(crate) const TEXT: u32 = 0x08;
pub(crate) const TEXT_CUSTOM_ANALYZER: u32 = 0x20;
pub(crate) const CROSS: u32 = 1 << 31;
pub(crate) const ARC_WIDTH: usize = 24;
pub(crate) const EDGE_WIDTH: usize = 72;
pub(crate) const REQUIRED: usize = 10;
pub(crate) const NODES: usize = 1;
pub(crate) const ALIVE: usize = 2;
pub(crate) const EXTERNAL: usize = 3;
pub(crate) const OUT_ROWS: usize = 4;
pub(crate) const OUT_ARCS: usize = 5;
pub(crate) const IN_ROWS: usize = 6;
pub(crate) const IN_ARCS: usize = 7;
pub(crate) const DEGREES: usize = 8;
pub(crate) const EDGES: usize = 9;
pub(crate) const POLICIES: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentHeader {
    pub tenant: TenantId,
    pub node_count: u32,
    pub capabilities: u32,
    /// Hash of fixed header fields and the complete ordered directory.
    pub directory_digest: [u8; 32],
}

/// A section of an immutable segment. Bytes returned by a reader retain the
/// original mapping, including after the reader and the segment are dropped.
#[derive(Clone, Debug)]
pub struct ExtensionBlock {
    pub kind: u32,
    pub count: usize,
    pub bytes: Bytes,
}

impl ExtensionBlock {
    pub const VECTOR_META: u32 = 0x100;
    pub const VECTOR_ROWS: u32 = 0x101;
    pub const VECTOR_CODES: u32 = 0x102;
    pub const VECTOR_NAVIGATION: u32 = 0x103;
    pub const VECTOR_F32: u32 = 0x104;
    pub const TEXT_DIRECTORY: u32 = 0x180;
    pub const TEXT_FILES: u32 = 0x181;
    pub const TEXT_DOC_MAP: u32 = 0x182;
    /// TA01 metadata, present exactly when the custom analyzer bit is set.
    pub const TEXT_ANALYZER: u32 = 0x184;
}

pub(crate) fn capability(kind: u32) -> Option<u32> {
    match kind {
        0x110..=0x116 => Some(VECTOR | 0x10),
        0x100..=0x17f => Some(VECTOR),
        ExtensionBlock::TEXT_ANALYZER => Some(TEXT | TEXT_CUSTOM_ANALYZER),
        0x180..=0x1ff => Some(TEXT),
        _ => None,
    }
}

pub(crate) struct ExtensionEntry {
    pub kind: u32,
    pub count: usize,
    pub range: Range<usize>,
}

pub(crate) fn validate_groups(
    capabilities: u32,
    kinds: impl Iterator<Item = u32>,
) -> SegmentResult<()> {
    let extended = capabilities & 0x10 != 0;
    let custom = capabilities & TEXT_CUSTOM_ANALYZER != 0;
    if capabilities & GRAPH != GRAPH
        || capabilities & !(GRAPH | VECTOR | TEXT | 0x10 | TEXT_CUSTOM_ANALYZER) != 0
        || (extended && capabilities & VECTOR == 0)
        || (custom && capabilities & TEXT == 0)
    {
        return Err(Invalid("unsupported capabilities"));
    }
    let mut vector_parts = 0;
    let mut text_parts = 0;
    let mut has_analyzer = false;
    let mut extended_parts = 0;
    for kind in kinds {
        // Sprint 3 graph-only files can contain opaque extensions. Still check
        // the analyzer bit against the directory for every segment below.
        if capabilities != GRAPH && capability(kind).is_some_and(|bits| capabilities & bits != bits)
        {
            return Err(Invalid("section without advertised capability"));
        }
        match kind {
            0x110..=0x116 => extended_parts += 1,
            0x100..=0x17f if extended => {
                return Err(Invalid("mixed or unknown revision 3 vector group"));
            }
            ExtensionBlock::VECTOR_META..=ExtensionBlock::VECTOR_F32 => vector_parts += 1,
            ExtensionBlock::TEXT_DIRECTORY..=ExtensionBlock::TEXT_DOC_MAP => text_parts += 1,
            ExtensionBlock::TEXT_ANALYZER => has_analyzer = true,
            _ => {}
        }
    }
    // The directory validates strict kind ordering, so each part occurs at most once.
    if custom != has_analyzer {
        return Err(Invalid("text analyzer capability mismatch"));
    }
    if (extended && extended_parts != 7)
        || (capabilities & VECTOR != 0 && !extended && vector_parts != 5)
        || (capabilities & TEXT != 0 && text_parts != 3)
    {
        return Err(Invalid("missing required modality section"));
    }
    Ok(())
}

pub fn content_id(node_count: u32, contents: &[u8]) -> SegmentId {
    let mut h = blake3::Hasher::new();
    h.update(&node_count.to_be_bytes()).update(contents);
    SegmentId(*h.finalize().as_bytes())
}

pub(crate) fn fixed<const N: usize>(b: &[u8], at: usize) -> SegmentResult<[u8; N]> {
    b.get(at..)
        .and_then(|tail| tail.first_chunk())
        .copied()
        .ok_or(Invalid("truncated field"))
}
pub(crate) fn usize64(b: &[u8], at: usize) -> SegmentResult<usize> {
    u64::from_be_bytes(fixed(b, at)?)
        .try_into()
        .map_err(|_| TooLarge)
}
pub(crate) fn descending_start(t: i64) -> u64 {
    !((t as u64) ^ (1 << 63))
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Section<'a> {
    pub data: &'a [u8],
    pub count: usize,
}
impl<'a> Section<'a> {
    pub fn record(self, i: usize, width: usize) -> SegmentResult<&'a [u8]> {
        let start = i.checked_mul(width).ok_or(TooLarge)?;
        self.data
            .get(start..)
            .and_then(|rest| rest.get(..width))
            .ok_or(Invalid("record outside section"))
    }
}
pub(crate) struct Layout<'a> {
    pub header: SegmentHeader,
    blocks: [Section<'a>; REQUIRED],
    pub extensions: Vec<ExtensionEntry>,
}
impl<'a> Layout<'a> {
    pub fn section(&self, kind: usize) -> Section<'a> {
        self.blocks[kind - 1]
    }
}

fn alignment(kind: u32) -> usize {
    if (0x100..0x200).contains(&kind) {
        64
    } else {
        8
    }
}
fn align(pos: usize, kind: u32) -> SegmentResult<usize> {
    let mask = alignment(kind) - 1;
    Ok(pos.checked_add(mask).ok_or(TooLarge)? & !mask)
}
fn digest(bytes: &[u8], directory: &[u8]) -> [u8; 32] {
    *blake3::Hasher::new()
        .update(bytes)
        .update(directory)
        .finalize()
        .as_bytes()
}
/// Only the fixed header and directory pages are read. The returned digest
/// can be matched against trusted metadata in the publishing catalog.
pub fn inspect(contents: &[u8]) -> SegmentResult<SegmentHeader> {
    Ok(layout(contents, false)?.header)
}

pub(crate) fn layout(contents: &[u8], verify_sections: bool) -> SegmentResult<Layout<'_>> {
    let header = contents.get(..HEADER).ok_or(Invalid("truncated header"))?;
    let sections = usize::from(u16::from_be_bytes(fixed(header, 6)?));
    if &header[..4] != b"OSEG" || u16::from_be_bytes(fixed(header, 4)?) != VERSION {
        return Err(Invalid("magic or version"));
    }
    let capabilities = u32::from_be_bytes(fixed(header, 12)?);
    if !(REQUIRED..=64).contains(&sections) || header[26..32] != [0; 6] {
        return Err(Invalid("directory count or capabilities"));
    }
    let node_count = u32::from_be_bytes(fixed(header, 8)?);
    if node_count > CROSS || usize64(header, 16)? != contents.len() {
        return Err(Invalid("node count or file length"));
    }
    let directory_end = HEADER + sections * ENTRY;
    let directory = contents
        .get(HEADER..directory_end)
        .ok_or(Invalid("truncated directory"))?;
    let directory_digest = digest(&header[..32], directory);
    if header[32..] != directory_digest {
        return Err(Checksum("directory"));
    }
    let mut blocks = [Section::default(); REQUIRED];
    let mut extensions = Vec::with_capacity(sections - REQUIRED);
    let mut end = directory_end;
    let mut previous_kind = 0;
    for (i, e) in directory.as_chunks::<ENTRY>().0.iter().enumerate() {
        let kind = u32::from_be_bytes(fixed(e, 0)?);
        if kind <= previous_kind
            || e[4..8] != [0; 4]
            || (i < REQUIRED && kind as usize != i + 1)
            || (i >= REQUIRED && kind < 0x100)
        {
            return Err(Invalid(
                "unknown required section or noncanonical directory order",
            ));
        }
        previous_kind = kind;
        let start = usize64(e, 8)?;
        let bytes = usize64(e, 16)?;
        let count = usize64(e, 24)?;
        if start != align(end, kind)? {
            return Err(Invalid("misaligned or overlapping section"));
        }
        let last = start.checked_add(bytes).ok_or(TooLarge)?;
        let data = contents
            .get(start..last)
            .ok_or(Invalid("section exceeds file length"))?;
        if verify_sections {
            if contents[end..start].iter().any(|&b| b != 0) {
                return Err(Invalid("nonzero alignment padding"));
            }
            if *blake3::hash(data).as_bytes() != e[32..64] {
                return Err(Checksum("section"));
            }
        }
        end = last;
        if i < REQUIRED {
            blocks[i] = Section { data, count };
        } else {
            extensions.push(ExtensionEntry {
                kind,
                count,
                range: start..last,
            });
        }
    }
    if end != contents.len() {
        return Err(Invalid("trailing bytes"));
    }
    validate_groups(capabilities, extensions.iter().map(|entry| entry.kind))?;
    for (i, b) in blocks.iter().enumerate() {
        let n = node_count as usize;
        let (width, expected) = match i + 1 {
            NODES => (8, Some(n)),
            ALIVE => (0, Some(n)),
            EXTERNAL => (8, None),
            OUT_ROWS | IN_ROWS => (8, Some(n + 1)),
            OUT_ARCS | IN_ARCS => (ARC_WIDTH, None),
            DEGREES => (16, Some(n)),
            EDGES => (EDGE_WIDTH, None),
            POLICIES => (1, None),
            _ => return Err(Invalid("unknown graph section")),
        };
        let len = if width == 0 {
            b.count.div_ceil(8)
        } else {
            b.count.checked_mul(width).ok_or(TooLarge)?
        };
        if b.data.len() != len
            || expected.is_some_and(|expected| expected != b.count)
            || (i + 1 == EXTERNAL && b.count > CROSS as usize)
        {
            return Err(Invalid("section dimensions"));
        }
    }
    Ok(Layout {
        header: SegmentHeader {
            node_count,
            capabilities,
            tenant: TenantId(u16::from_be_bytes(fixed(header, 24)?)),
            directory_digest,
        },
        blocks,
        extensions,
    })
}

pub(crate) struct Block {
    pub kind: u32,
    pub count: usize,
    pub bytes: Vec<u8>,
}
impl Block {
    pub fn new(kind: usize, count: usize, bytes: Vec<u8>) -> Self {
        Self {
            kind: kind as u32,
            count,
            bytes,
        }
    }
}
pub(crate) fn assemble(tenant: TenantId, nodes: u32, blocks: Vec<Block>) -> SegmentResult<Vec<u8>> {
    let sections: Vec<_> = blocks
        .iter()
        .map(|b| (b.kind, b.count, b.bytes.as_slice()))
        .collect();
    assemble_sections(tenant, nodes, GRAPH, &sections)
}

pub(crate) fn assemble_sections(
    tenant: TenantId,
    nodes: u32,
    capabilities: u32,
    blocks: &[(u32, usize, &[u8])],
) -> SegmentResult<Vec<u8>> {
    if !(REQUIRED..=64).contains(&blocks.len()) {
        return Err(Invalid("directory count"));
    }
    let dir_end = HEADER + ENTRY * blocks.len();
    let mut length = dir_end;
    for &(kind, _, bytes) in blocks {
        length = align(length, kind)?
            .checked_add(bytes.len())
            .ok_or(TooLarge)?;
    }
    let mut out = Vec::with_capacity(length);
    out.resize(dir_end, 0);
    out[..4].copy_from_slice(b"OSEG");
    out[4..6].copy_from_slice(&VERSION.to_be_bytes());
    out[6..8].copy_from_slice(&(blocks.len() as u16).to_be_bytes());
    out[8..12].copy_from_slice(&nodes.to_be_bytes());
    out[12..16].copy_from_slice(&capabilities.to_be_bytes());
    out[16..24].copy_from_slice(&(length as u64).to_be_bytes());
    out[24..26].copy_from_slice(&tenant.0.to_be_bytes());
    for (i, &(kind, count, bytes)) in blocks.iter().enumerate() {
        let pos = align(out.len(), kind)?;
        let p = HEADER + i * ENTRY;
        out[p..p + 4].copy_from_slice(&kind.to_be_bytes());
        out[p + 8..p + 16].copy_from_slice(&(pos as u64).to_be_bytes());
        out[p + 16..p + 24].copy_from_slice(&(bytes.len() as u64).to_be_bytes());
        out[p + 24..p + 32].copy_from_slice(&(count as u64).to_be_bytes());
        out[p + 32..p + 64].copy_from_slice(blake3::hash(bytes).as_bytes());
        out.resize(pos, 0);
        out.extend_from_slice(bytes);
    }
    let hash = digest(&out[..32], &out[HEADER..dir_end]);
    out[32..64].copy_from_slice(&hash);
    Ok(out)
}
