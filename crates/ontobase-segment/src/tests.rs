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

fn sprint3_fixture() -> UnifiedSegment {
    let contents = Bytes::from_static(include_bytes!(
        "../tests/fixtures/sprint3-3546e78-graph.oseg"
    ));
    let hash =
        blake3::Hash::from_hex("2790c152c89639347e427b7c249db1ba02a6e232368ba4b9c985fbc991392f1d")
            .unwrap();
    UnifiedSegment {
        id: SegmentId(*hash.as_bytes()),
        node_count: 2,
        contents,
    }
}

#[test]
fn sprint3_graph_fixture_keeps_identity_liveness_both_directions_and_taint() {
    let seg = sprint3_fixture();
    verify(&seg).unwrap();
    let reader = SegmentReader::open(&seg).unwrap();
    assert_eq!(reader.header().capabilities, 0x03);
    assert_eq!(reader.header().tenant, TENANT);
    assert_eq!(reader.node(LocalOrdinal(0)).unwrap(), node(1));
    assert!(reader.is_alive(LocalOrdinal(0)).unwrap());
    assert!(!reader.is_alive(LocalOrdinal(1)).unwrap());
    for (ord, dir, ids) in [
        (LocalOrdinal(0), Direction::Out, [3, 4, 2, 1]),
        (LocalOrdinal(1), Direction::In, [6, 4, 2, 5]),
    ] {
        let rows = reader
            .neighbors(ord, dir)
            .unwrap()
            .collect::<SegmentResult<Vec<_>>>()
            .unwrap();
        assert_eq!(
            rows.iter()
                .map(|f| f.handle.id.sequence())
                .collect::<Vec<_>>(),
            ids
        );
        assert!(
            rows.iter()
                .all(|f| f.handle.trust == TrustTier::ExternalUntrusted
                    && f.handle.policy_tags.contains("regulated"))
        );
    }
    assert!(
        reader
            .extension(format::ExtensionBlock::VECTOR_META)
            .is_none()
    );
}

fn group(kinds: std::ops::RangeInclusive<u32>) -> Vec<format::ExtensionBlock> {
    kinds
        .map(|kind| format::ExtensionBlock {
            kind,
            count: 1,
            bytes: Bytes::from_static(b"payload for directory boundary tests"),
        })
        .collect()
}

fn sign_directory(raw: &mut [u8]) {
    let count = u16::from_be_bytes(raw[6..8].try_into().unwrap()) as usize;
    let hash = blake3::Hasher::new()
        .update(&raw[..32])
        .update(&raw[64..64 * (1 + count)])
        .finalize();
    raw[32..64].copy_from_slice(hash.as_bytes());
}

#[test]
fn optional_groups_round_trip_share_the_original_bytes_and_retain_owners() {
    use crate::writer::attach_extensions;
    let base = sprint3_fixture();
    let vectors = vector::encode_fields(
        2,
        &[vector::VectorField {
            spec: vector::VectorSpec {
                predicate: PredId::new(1),
                model_id: 0,
                dim: 2,
                bit_width: 2,
                metric: VectorMetric::SquaredL2,
            },
            rows: vec![vector::VectorRow {
                ordinal: LocalOrdinal(0),
                valid_start: TimestampNs(0),
                values: &[1., 2.],
            }],
        }],
    )
    .unwrap();
    let documents = text::build_text_blocks(2, &[(LocalOrdinal(0), "shared file bytes")]).unwrap();
    let vector = attach_extensions(&base, vectors.clone()).unwrap();
    let text = attach_extensions(&base, documents.clone()).unwrap();
    assert_eq!(inspect(&vector.contents).unwrap().capabilities, 0x07);
    assert_eq!(inspect(&text.contents).unwrap().capabilities, 0x0b);
    let packed = attach_extensions(&vector, documents.clone()).unwrap();
    verify(&packed).unwrap();
    assert_ne!(base.id, packed.id);
    let reverse = attach_extensions(&text, vectors.clone()).unwrap();
    assert_eq!(reverse.id, packed.id);
    let reader = SegmentReader::open(&packed).unwrap();
    assert_eq!(reader.header().capabilities, 0x0f);
    for (i, kind) in (0x100..=0x104).chain(0x180..=0x182).enumerate() {
        let entry = 64 * (1 + 10 + i);
        let pos =
            u64::from_be_bytes(packed.contents[entry + 8..entry + 16].try_into().unwrap()) as usize;
        let block = reader.extension(kind).unwrap();
        assert_eq!(
            block.count,
            vectors
                .iter()
                .chain(&documents)
                .find(|b| b.kind == kind)
                .unwrap()
                .count
        );
        assert_eq!(pos % 64, 0);
        assert_eq!(block.bytes.as_ptr(), packed.contents[pos..].as_ptr());
    }
    assert!(reader.extension(0x17f).is_none());
    let slice = reader.extension(0x181).unwrap().bytes;
    drop(packed);
    assert_eq!(
        slice,
        documents.iter().find(|b| b.kind == 0x181).unwrap().bytes
    );
}

#[test]
fn analyzer_capability_and_metadata_must_agree_even_after_resigning() {
    let base = sprint3_fixture();
    let spec = text::AnalyzerSpec {
        profile: "keyword".into(),
        epoch: 7,
    };
    let blocks = text::build_text_blocks_with_analyzer(
        2,
        &[(LocalOrdinal(0), "One keyword")],
        &spec,
        tantivy::tokenizer::TextAnalyzer::from(tantivy::tokenizer::RawTokenizer::default()),
    )
    .unwrap();
    let custom = attach_extensions(&base, blocks).unwrap();
    verify(&custom).unwrap();
    let reader = SegmentReader::open(&custom).unwrap();
    assert_eq!(reader.header().capabilities, 0x2b);
    assert_eq!(ExtensionBlock::TEXT_ANALYZER, 0x184);
    let metadata = reader.extension(ExtensionBlock::TEXT_ANALYZER).unwrap();
    assert_eq!(&metadata.bytes[..], b"TA01\0\0\0\x07keyword\0\0\0\x07");
    assert!(reader.extension(0x183).is_none());
    assert!(search_fields::vector_specs(&custom).is_err()); // missing ACL

    let default = attach_extensions(
        &base,
        text::build_text_blocks(2, &[(LocalOrdinal(0), "One keyword")]).unwrap(),
    )
    .unwrap();
    for (segment, flags) in [
        (&base, 0x23_u32),
        (&default, 0x2b),
        (&custom, 0x0b),
        (&custom, 3),
    ] {
        let mut raw = segment.contents.to_vec();
        raw[12..16].copy_from_slice(&flags.to_be_bytes());
        sign_directory(&mut raw);
        assert!(inspect(&raw).is_err(), "caps={flags:#x}");
        let forged = UnifiedSegment {
            id: content_id(2, &raw),
            contents: raw.into(),
            node_count: 2,
        };
        assert!(SegmentReader::open(&forged).is_err(), "caps={flags:#x}");
        assert!(text::TextIndex::open(&forged).is_err());
        assert!(verify(&forged).is_err());
    }
}

#[test]
fn versioned_text_preserves_original_authorization_rows_in_both_layouts() {
    let graph = encode_segment(TENANT, &[(node(1), true)], &[]).unwrap();
    let fields = [FieldChange {
        fact: edge(1, 1, 7, 2, 1),
        model_id: 42,
        format: FieldFormat::Text,
        value: Some(FieldValue::Text("Text with a policy".into())),
    }];
    let legacy = search_fields::seal(graph.clone(), &fields).unwrap();
    let explicit = search_fields::seal_with_analyzer(
        graph.clone(),
        &fields,
        &text::AnalyzerSpec::default_spec(),
        text::analyzer(),
    )
    .unwrap();
    assert_eq!(legacy.contents, explicit.contents);
    assert_eq!(legacy.id, explicit.id);
    let old = SegmentReader::open(&legacy).unwrap();
    assert_eq!(old.header().capabilities, 0x0b);
    assert!(old.extension(0x184).is_none());
    let original = old.extension(0x183).unwrap();
    assert_eq!(original.bytes[0], 1); // inferred fact
    let spec = text::AnalyzerSpec {
        profile: "keyword".into(),
        epoch: 7,
    };
    let custom = search_fields_v2::seal_with_analyzer(
        graph,
        &[fields[0].clone().into()],
        &Default::default(),
        &spec,
        tantivy::tokenizer::TextAnalyzer::from(tantivy::tokenizer::RawTokenizer::default()),
    )
    .unwrap();
    verify(&custom).unwrap();
    let reader = SegmentReader::open(&custom).unwrap();
    assert_eq!(reader.header().capabilities, 0x2b);
    let witness = reader.extension(0x183).unwrap();
    assert_eq!(witness.count, original.count);
    assert_eq!(witness.bytes, original.bytes);
    assert!(reader.extension(0x184).unwrap().bytes.starts_with(b"TA01"));
    let stored = search_fields::StoredFields::open(&reader).unwrap();
    assert!(search_fields::vector_specs(&custom).unwrap().is_empty());
    assert_eq!(stored.texts[0].key(), fields[0].key());
    assert_eq!(
        stored.texts[0].fact.handle.policy_tags,
        fields[0].fact.handle.policy_tags
    );
    assert_eq!(
        stored.texts[0].fact.handle.trust,
        TrustTier::ExternalUntrusted
    );
    assert!(search_fields::fields(&custom).is_err());
}

#[test]
fn directory_rejects_invalid_capability_combinations_offsets_and_duplicates() {
    use crate::writer::attach_extensions;
    let base = sprint3_fixture();
    assert!(attach_extensions(&base, group(0x100..=0x103)).is_err());
    assert!(attach_extensions(&base, group(0x200..=0x200)).is_err());
    let text = attach_extensions(&base, group(0x180..=0x182)).unwrap();
    assert!(attach_extensions(&text, group(0x180..=0x182)).is_err());
    for invalid in [0, 1, 2, 0x10 | 3, 0x07, 0x0f] {
        let mut raw = text.contents.to_vec();
        raw[12..16].copy_from_slice(&u32::to_be_bytes(invalid));
        sign_directory(&mut raw);
        assert!(inspect(&raw).is_err(), "caps={invalid:#x}");
    }
    for (field, value) in [(8, 1u64), (16, u64::MAX)] {
        let mut raw = text.contents.to_vec();
        let at = 64 * 11 + field;
        raw[at..at + 8].copy_from_slice(&value.to_be_bytes());
        sign_directory(&mut raw);
        assert!(inspect(&raw).is_err());
    }
    let mut raw = text.contents.to_vec();
    raw[64 * 12..64 * 12 + 4].copy_from_slice(&0x180u32.to_be_bytes());
    sign_directory(&mut raw);
    assert!(inspect(&raw).is_err());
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
