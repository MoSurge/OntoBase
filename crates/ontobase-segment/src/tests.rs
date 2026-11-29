use super::*;
use crate::format::{self, ALIVE, ARC_WIDTH, Block, EXTERNAL, IN_ARCS, NODES, OUT_ARCS, OUT_ROWS};
use ontobase_id::EntityId;
use ontobase_traits::*;
use std::sync::Arc;

const TENANT: TenantId = TenantId(7);
fn node(n: u64) -> NodeId {
    NodeId::Entity(EntityId::new(11, n).unwrap())
}
fn edge(n: u64, s: u64, p: u32, o: u64, t: i64) -> FactRecord {
    FactRecord {
        subject: node(s),
        predicate: PredId::new(p),
        object: EncodedValue::node(node(o)),
        handle: FactHandle {
            id: FactId::new(32, n).unwrap(),
            namespace: "审计".into(),
            tenant: TENANT,
            kind: FactKind::Inferred,
            trust: TrustTier::ExternalUntrusted,
            policy_tags: Arc::new(PolicyTagSet::from(["异常".into(), "regulated".into()])),
        },
        valid: ValidInterval::new(TimestampNs(t), Some(TimestampNs(i64::MAX))).unwrap(),
        confidence: Confidence::from_bits(0x3800).unwrap(),
        props_ref: Some(PropsRef(u64::MAX)),
    }
}

#[test]
fn deterministic_bidirectional_csr_preserves_order_degree_and_full_edge_metadata() {
    let nodes = [(node(2), false), (node(1), true)];
    let facts = [
        edge(1, 1, 8, 99, -9),
        edge(2, 1, 8, 2, -10),
        edge(3, 1, 7, 99, 8),
        edge(4, 1, 8, 2, 9),
        edge(5, 73, 12, 2, -5),
        edge(6, 2, 7, 2, 0),
    ];
    let seg = encode_segment(TENANT, &nodes, &facts).unwrap();
    verify(&seg).unwrap();
    let rev = encode_segment(
        TENANT,
        &[nodes[1], nodes[0]],
        &facts.clone().into_iter().rev().collect::<Vec<_>>(),
    )
    .unwrap();
    assert_eq!(rev.id, seg.id);
    assert_eq!(rev.contents, seg.contents);
    assert_eq!(
        &seg.contents[..16],
        &[79, 83, 69, 71, 0, 1, 0, 10, 0, 0, 0, 2, 0, 0, 0, 3]
    );
    let r = SegmentReader::open(&seg).unwrap();
    assert_eq!(r.header().tenant, TENANT);
    let a = r.ordinal(node(1)).unwrap().unwrap();
    let b = r.ordinal(node(2)).unwrap().unwrap();
    assert_eq!(r.ordinal(node(99)).unwrap(), None);
    assert_eq!((a.0, b.0), (0, 1));
    assert_eq!(r.node(a).unwrap(), node(1));
    let bitmap = r.alive_bitmap().unwrap();
    assert_eq!(bitmap.ordinals().iter().collect::<Vec<_>>(), [a.0]);
    let other = encode_segment(TENANT, &[(node(42), true)], &[]).unwrap();
    assert!(bitmap.contains(seg.id, a));
    assert!(!bitmap.contains(other.id, a));
    assert!(!r.is_alive(b).unwrap());
    for (dir, ord, expected) in [
        (Direction::Out, a, vec![3, 4, 2, 1]),
        (Direction::In, b, vec![6, 4, 2, 5]),
        (Direction::In, a, vec![]),
        (Direction::Out, b, vec![6]),
    ] {
        let got = r
            .neighbors(ord, dir)
            .unwrap()
            .collect::<SegmentResult<Vec<_>>>()
            .unwrap();
        assert_eq!(r.degree(ord, dir).unwrap(), expected.len() as u64);
        assert_eq!(
            got.iter()
                .map(|f| f.handle.id.sequence())
                .collect::<Vec<_>>(),
            expected
        );
        for f in got {
            let original = &facts[(f.handle.id.sequence() - 1) as usize];
            assert_eq!(f.handle, original.handle);
            assert_eq!(f.props_ref, original.props_ref);
            assert_eq!(f.confidence, original.confidence);
            assert_eq!(f.valid, original.valid);
            assert_eq!(f.subject, original.subject);
            assert_eq!(f.object, original.object);
        }
    }
    let l = format::layout(&seg.contents, false).unwrap();
    let cross = l.section(OUT_ARCS).record(3, ARC_WIDTH).unwrap();
    // External nodes 73 and 99 map to slots 0 and 1. Neither is a local ordinal.
    assert_eq!(&cross[4..8], &[0x80, 0, 0, 1]);
    assert_eq!(l.section(EXTERNAL).count, 2);
}

fn blocks(segment: &UnifiedSegment) -> Vec<Block> {
    let layout = format::layout(&segment.contents, false).unwrap();
    (1..=format::REQUIRED)
        .map(|kind| {
            let b = layout.section(kind);
            Block::new(kind, b.count, b.data.to_vec())
        })
        .collect()
}
fn rebuild(blocks: Vec<Block>, nodes: u32) -> UnifiedSegment {
    let bytes = format::assemble(TENANT, nodes, blocks).unwrap();
    UnifiedSegment {
        id: content_id(nodes, &bytes),
        node_count: nodes,
        contents: bytes.into(),
    }
}
#[test]
fn aligned_directory_is_checked_without_reading_modality_payloads() {
    let seg = encode_segment(TENANT, &[(node(1), true)], &[]).unwrap();
    let mut all = blocks(&seg);
    all.push(Block::new(0x100, 1, vec![0x8d; 129]));
    let seg = rebuild(all, 1);
    verify(&seg).unwrap();
    let entries = seg.contents[64..64 + 11 * 64].as_chunks::<64>().0;
    for entry in entries {
        let offset = u64::from_be_bytes(entry[8..16].try_into().unwrap());
        assert_eq!(offset % 8, 0);
    }
    let pos = u64::from_be_bytes(entries[10][8..16].try_into().unwrap()) as usize;
    assert_eq!(pos % 64, 0);
    let mut bytes = seg.contents.to_vec();
    bytes[pos] ^= 1;
    let broken = UnifiedSegment {
        contents: bytes.clone().into(),
        ..seg.clone()
    };
    assert!(SegmentReader::open(&broken).is_ok()); // cheap cold open
    assert!(matches!(
        verify(&broken),
        Err(SegmentError::Checksum("content address"))
    ));
    let recomputed = UnifiedSegment {
        id: content_id(1, &bytes),
        ..broken
    };
    assert!(matches!(
        verify(&recomputed),
        Err(SegmentError::Checksum("section"))
    ));
    bytes[64 + 9] ^= 0x80;
    assert!(matches!(
        inspect(&bytes),
        Err(SegmentError::Checksum("directory"))
    ));
    for n in [0, 63, 64, 64 + 10 * 64, seg.contents.len() - 1] {
        assert!(inspect(&seg.contents[..n]).is_err());
    }
}

#[test]
fn self_consistent_hashes_cannot_hide_invalid_cross_codes_rows_or_identity() {
    let seg = encode_segment(
        TENANT,
        &[(node(1), true), (node(2), true)],
        &[edge(1, 1, 4, 9, 4), edge(2, 1, 4, 2, -1)],
    )
    .unwrap();
    for (kind, at, wrong) in [
        (OUT_ARCS, ARC_WIDTH + 7, 0xff), // external slot 255
        (OUT_ROWS, 7, 1),                // first offset would skip an edge
        (IN_ARCS, 23, 0xff),             // missing metadata
        (NODES, 0, 0xff),                // unknown entity tag
        (ALIVE, 0, 0xff),                // nonzero bitmap padding
        (format::EDGES, 21, 3),          // unknown TrustTier
        (format::EDGES, 69, 0xff),       // foreign tenant hidden in metadata
        (format::EDGES, 63, 0xff),       // policy pool offset out of bounds
    ] {
        let mut all = blocks(&seg);
        all[kind - 1].bytes[at] = wrong;
        let forged = rebuild(all, 2);
        assert!(SegmentReader::open(&forged).is_ok());
        assert!(verify(&forged).is_err(), "kind {kind}, offset {at}");
    }
    let mut bad = blocks(&seg);
    bad[OUT_ARCS - 1].bytes.rotate_left(ARC_WIDTH);
    assert!(verify(&rebuild(bad, 2)).is_err());
}

#[test]
fn writer_rejects_ambiguous_edges_foreign_tenants_and_duplicate_nodes() {
    let nodes = [(node(1), true)];
    let f = edge(1, 1, 17, 2, -1);
    assert!(encode_segment(TENANT, &[nodes[0], nodes[0]], &[]).is_err());
    assert!(encode_segment(TenantId(111), &nodes, std::slice::from_ref(&f)).is_err());
    assert!(encode_segment(TENANT, &[], std::slice::from_ref(&f)).is_err());
    assert!(encode_segment(TENANT, &nodes, &[f.clone(), f.clone()]).is_err());
    let literal = FactRecord {
        object: EncodedValue::int64(2),
        ..f
    };
    assert!(encode_segment(TENANT, &nodes, &[literal]).is_err());
    verify(&encode_segment(TENANT, &[], &[]).unwrap()).unwrap();
}

#[test]
fn manifest_requires_matching_cross_segment_projections_and_node_liveness() {
    let source = [(node(1), true)];
    let dest = [(node(2), true)];
    let fact = edge(1, 1, 7, 2, -7);
    let encode = |nodes: &[(NodeId, bool)], facts: &[FactRecord]| {
        encode_segment(TENANT, nodes, facts).unwrap()
    };
    let out = encode(&source, std::slice::from_ref(&fact));
    let incoming = encode(&dest, std::slice::from_ref(&fact));
    verify_graph_set(&[]).unwrap();
    verify_graph_set(&[out.clone(), incoming.clone()]).unwrap();
    assert!(verify_graph_set(std::slice::from_ref(&out)).is_err()); // unresolved target
    assert!(verify_graph_set(&[out.clone(), encode(&dest, &[])]).is_err()); // owner without the inverse
    let dead = encode(&[(node(1), false)], &[]);
    assert!(verify_graph_set(&[out.clone(), incoming.clone(), dead]).is_err());
    for variant in 0..5 {
        let mut altered = fact.clone();
        match variant {
            0 => altered.handle.trust = TrustTier::SystemVerified,
            1 => altered.handle.id = FactId::new(7, 997).unwrap(),
            2 => altered.handle.policy_tags = Arc::new(PolicyTagSet::new()),
            3 => altered.valid = ValidInterval::new(altered.valid.start(), None).unwrap(),
            _ => altered.props_ref = None,
        }
        let incoming = encode(&dest, &[altered]);
        verify(&incoming).unwrap();
        assert!(verify_graph_set(&[out.clone(), incoming]).is_err());
    }
    // Distinct files cannot both supply the one outgoing projection.
    let extra = encode(&[(node(1), true), (node(44), true)], &[fact]);
    assert!(verify_graph_set(&[out, incoming, extra]).is_err());
}
