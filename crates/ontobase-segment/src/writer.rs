use std::collections::{BTreeMap, BTreeSet};

use ontobase_id::Value;
use ontobase_traits::{
    FactHandle, FactRecord, NodeId, PredId, TenantId, TrustTier, UnifiedSegment,
};

use crate::format::*;
use SegmentError::{Invalid, TooLarge};

pub(crate) type EdgeKey = (u8, NodeId, PredId, NodeId, i64);
pub(crate) fn edge_key(f: &FactRecord, object: NodeId) -> EdgeKey {
    (
        f.handle.kind as u8,
        f.subject,
        f.predicate,
        object,
        f.valid.start().0,
    )
}

pub(crate) fn target(f: &FactRecord) -> SegmentResult<NodeId> {
    match f.object.decode(None) {
        Ok(Value::Node(id)) => Ok(id),
        _ => Err(Invalid("CSR requires a node-valued fact")),
    }
}

fn put_text(bytes: &mut Vec<u8>, s: &str) -> SegmentResult<()> {
    bytes.extend(u32::try_from(s.len()).map_err(|_| TooLarge)?.to_be_bytes());
    bytes.extend_from_slice(s.as_bytes());
    Ok(())
}
fn policy(handle: &FactHandle) -> SegmentResult<Vec<u8>> {
    let mut value = Vec::new();
    put_text(&mut value, &handle.namespace)?;
    value.extend(
        u32::try_from(handle.policy_tags.len())
            .map_err(|_| TooLarge)?
            .to_be_bytes(),
    );
    for tag in handle.policy_tags.iter() {
        put_text(&mut value, tag)?;
    }
    Ok(value)
}
fn metadata(out: &mut Vec<u8>, f: &FactRecord, object: NodeId, policy: (u64, u32)) {
    out.extend(f.subject.to_be_bytes());
    out.extend(object.to_be_bytes());
    out.extend(f.predicate.to_be_bytes());
    out.push(f.handle.kind as u8);
    out.push(match f.handle.trust {
        TrustTier::SystemVerified => 0,
        TrustTier::UserDirect => 1,
        TrustTier::ExternalUntrusted => 2,
    });
    out.extend(f.confidence.to_bits().to_be_bytes());
    out.extend(f.handle.id.to_be_bytes());
    out.extend(f.valid.start().0.to_be_bytes());
    out.extend(f.valid.end().map_or(0, |end| end.0).to_be_bytes());
    out.extend(f.props_ref.map_or(0, |p| p.0).to_be_bytes());
    out.extend(policy.0.to_be_bytes());
    out.extend(policy.1.to_be_bytes());
    out.extend(f.handle.tenant.0.to_be_bytes());
    let flags = u16::from(f.valid.end().is_some()) | u16::from(f.props_ref.is_some()) << 1;
    out.extend(flags.to_be_bytes());
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ArcSlot {
    owner: u32,
    predicate: PredId,
    target: u32,
    reverse_start: u64,
    metadata: u64,
}
fn csr(node_count: usize, mut arcs: Vec<ArcSlot>) -> (Vec<u64>, Vec<u8>) {
    arcs.sort_unstable();
    let mut offsets = vec![0; node_count + 1];
    let mut bytes = Vec::with_capacity(arcs.len() * ARC_WIDTH);
    for arc in arcs {
        offsets[arc.owner as usize + 1] += 1;
        bytes.extend(arc.predicate.to_be_bytes());
        bytes.extend(arc.target.to_be_bytes());
        bytes.extend(arc.reverse_start.to_be_bytes());
        bytes.extend(arc.metadata.to_be_bytes());
    }
    for i in 1..offsets.len() {
        offsets[i] += offsets[i - 1];
    }
    (offsets, bytes)
}

/// Seal the directed node-valued facts incident to this segment's local nodes.
/// For cross-segment edges, each owning segment receives the incident fact so
/// its local endpoint can be traversed in the corresponding direction.
pub fn encode_segment(
    tenant: TenantId,
    nodes: &[(NodeId, bool)],
    facts: &[FactRecord],
) -> SegmentResult<UnifiedSegment> {
    if nodes.len() > CROSS as usize {
        return Err(TooLarge);
    }
    let owned = nodes.iter().copied().collect::<BTreeMap<_, _>>();
    if owned.len() != nodes.len() {
        return Err(Invalid("duplicate local node"));
    }
    let mut codes = BTreeMap::new();
    let mut node_bytes = Vec::new();
    let mut alive = vec![0u8; owned.len().div_ceil(8)];
    for (index, (id, live)) in owned.into_iter().enumerate() {
        codes.insert(id, index as u32);
        node_bytes.extend(id.to_be_bytes());
        if live {
            alive[index / 8] |= 1 << (index % 8);
        }
    }
    let mut externals = BTreeSet::new();
    let mut sorted = BTreeMap::new();
    for f in facts {
        if f.handle.tenant != tenant {
            return Err(Invalid("foreign tenant in edge"));
        }
        let object = target(f)?;
        if !codes.contains_key(&f.subject) && !codes.contains_key(&object) {
            return Err(Invalid("edge without local endpoint"));
        }
        for id in [f.subject, object] {
            if !codes.contains_key(&id) {
                externals.insert(id);
            }
        }
        if sorted.insert(edge_key(f, object), f).is_some() {
            return Err(Invalid("duplicate logical edge interval"));
        }
    }
    if externals.len() > CROSS as usize {
        return Err(TooLarge);
    }
    let external_count = externals.len();
    let mut external_bytes = Vec::new();
    for (index, id) in externals.into_iter().enumerate() {
        codes.insert(id, CROSS | index as u32);
        external_bytes.extend(id.to_be_bytes());
    }
    let mut metadata_bytes = Vec::new();
    let mut policies = BTreeMap::new();
    let mut policy_bytes = Vec::new();
    let mut outgoing = Vec::new();
    let mut incoming = Vec::new();
    for (index, ((_, subject, predicate, object, start), f)) in sorted.into_iter().enumerate() {
        let policy_key = policy(&f.handle)?;
        let policy_ref = if let Some(&r) = policies.get(&policy_key) {
            r
        } else {
            let r = (
                policy_bytes.len() as u64,
                u32::try_from(policy_key.len()).map_err(|_| TooLarge)?,
            );
            policy_bytes.extend_from_slice(&policy_key);
            policies.insert(policy_key, r);
            r
        };
        metadata(&mut metadata_bytes, f, object, policy_ref);
        let source = *codes.get(&subject).ok_or(Invalid("missing subject"))?;
        let dest = *codes.get(&object).ok_or(Invalid("missing object"))?;
        let arc = ArcSlot {
            owner: source,
            predicate,
            target: dest,
            reverse_start: descending_start(start),
            metadata: index as u64,
        };
        if source < CROSS {
            outgoing.push(arc);
        }
        if dest < CROSS {
            incoming.push(ArcSlot {
                owner: dest,
                target: source,
                ..arc
            });
        }
    }
    let n = nodes.len();
    let (out_offsets, out_arcs) = csr(n, outgoing);
    let (in_offsets, in_arcs) = csr(n, incoming);
    let mut degrees = Vec::new();
    for i in 0..n {
        degrees.extend((out_offsets[i + 1] - out_offsets[i]).to_be_bytes());
        degrees.extend((in_offsets[i + 1] - in_offsets[i]).to_be_bytes());
    }
    let offsets = |v: Vec<u64>| v.into_iter().flat_map(u64::to_be_bytes).collect();
    let blocks = vec![
        Block::new(NODES, n, node_bytes),
        Block::new(ALIVE, n, alive),
        Block::new(EXTERNAL, external_count, external_bytes),
        Block::new(OUT_ROWS, n + 1, offsets(out_offsets)),
        Block::new(OUT_ARCS, out_arcs.len() / ARC_WIDTH, out_arcs),
        Block::new(IN_ROWS, n + 1, offsets(in_offsets)),
        Block::new(IN_ARCS, in_arcs.len() / ARC_WIDTH, in_arcs),
        Block::new(DEGREES, n, degrees),
        Block::new(EDGES, facts.len(), metadata_bytes),
        Block::new(POLICIES, policy_bytes.len(), policy_bytes),
    ];
    let node_count = n as u32;
    let contents = assemble(tenant, node_count, blocks)?;
    Ok(UnifiedSegment {
        id: content_id(node_count, &contents),
        node_count,
        contents: contents.into(),
    })
}

/// Add complete modality section groups to an authenticated graph or hybrid
/// segment. Existing sections keep their contents. New kinds must be unique.
pub fn attach_extensions(
    segment: &UnifiedSegment,
    blocks: Vec<ExtensionBlock>,
) -> SegmentResult<UnifiedSegment> {
    crate::verify(segment)?;
    let layout = layout(&segment.contents, false)?;
    let mut capabilities = layout.header.capabilities;
    let mut sections = Vec::with_capacity(REQUIRED + layout.extensions.len());
    for kind in 1..=REQUIRED {
        let section = layout.section(kind);
        sections.push((kind as u32, section.count, section.data));
    }
    for entry in &layout.extensions {
        sections.push((
            entry.kind,
            entry.count,
            &segment.contents[entry.range.clone()],
        ));
    }
    if blocks.len() > 64 - sections.len() {
        return Err(Invalid("too many extension sections"));
    }
    for block in &blocks {
        capabilities |= capability(block.kind).ok_or(Invalid("unassigned extension kind"))?;
        sections.push((block.kind, block.count, block.bytes.as_ref()));
    }
    sections.sort_unstable_by_key(|section| section.0);
    if sections.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(Invalid("duplicate extension section"));
    }
    validate_groups(
        capabilities,
        sections[REQUIRED..].iter().map(|section| section.0),
    )?;
    let node_count = segment.node_count;
    let contents = assemble_sections(layout.header.tenant, node_count, capabilities, &sections)?;
    Ok(UnifiedSegment {
        id: content_id(node_count, &contents),
        node_count,
        contents: contents.into(),
    })
}
