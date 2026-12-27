use super::*;
use crate::{attach_extensions, encode_segment, format::TEXT_CUSTOM_ANALYZER};
use ontobase_id::EntityId;
use ontobase_traits::{NodeId, TenantId};
use tantivy::tokenizer::RawTokenizer;

fn graph() -> UnifiedSegment {
    let node = NodeId::Entity(EntityId::new(1, 1).unwrap());
    encode_segment(TenantId(1), &[(node, true)], &[]).unwrap()
}

fn spec(epoch: u32) -> AnalyzerSpec {
    AnalyzerSpec {
        profile: "raw.v2_test-1".into(),
        epoch,
    }
}

fn raw() -> TextAnalyzer {
    TextAnalyzer::from(RawTokenizer::default())
}

#[test]
fn default_blocks_and_segment_bytes_are_identical() {
    let implicit = AnalyzerSpec::default_spec();
    assert_eq!((&*implicit.profile, implicit.epoch), ("default", 0));
    let mut legacy = Schema::builder();
    legacy.add_text_field("body", TEXT | STORED);
    legacy.add_u64_field("source_row", FAST);
    assert_eq!(schema("default").0, legacy.build());

    let docs = [(LocalOrdinal(0), "Mixed CASE!"), (LocalOrdinal(0), "東京")];
    for documents in [&docs[..], &docs[..0]] {
        let old = build_text_blocks(1, documents).unwrap();
        // Even a caller supplying the wrong analyzer cannot rebind the default.
        let explicit = build_text_blocks_with_analyzer(1, documents, &implicit, raw()).unwrap();
        assert_eq!(old.len(), 3);
        assert_eq!(old.len(), explicit.len());
        for (a, b) in old.iter().zip(&explicit) {
            assert_eq!((a.kind, a.count), (b.kind, b.count));
            assert_eq!(a.bytes, b.bytes, "block {:#x}", a.kind);
        }
        let graph = graph();
        let a = attach_extensions(&graph, old).unwrap();
        let b = attach_extensions(&graph, explicit).unwrap();
        assert_eq!(a.contents, b.contents);
        let reader = SegmentReader::open(&a).unwrap();
        assert_eq!(reader.header().capabilities & TEXT_CUSTOM_ANALYZER, 0);
        assert!(reader.extension(ExtensionBlock::TEXT_ANALYZER).is_none());
        let index = TextIndex::open(&a).unwrap();
        assert_eq!(index.analyzer_spec(), &implicit);
        let hits = index.candidates(&tokenize("CASE"), |_, _| true).unwrap();
        assert_eq!(hits.matches.len(), usize::from(!documents.is_empty()));
    }
}

#[test]
fn equal_size_tantivy_segments_keep_their_source_rows() {
    let docs = ["alpha", "beta", "gamma", "delta"].map(|s| (LocalOrdinal(0), s));
    let build = || {
        let (schema, body, source) = schema("default");
        let dir = RamDirectory::create();
        let index = Index::create(dir.clone(), schema, Default::default()).unwrap();
        let mut writer = index
            .writer_with_num_threads::<TantivyDocument>(1, 20_000_000)
            .unwrap();
        writer.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy));
        // Force three physical segments with sizes 1, 1, 2 without depending on
        // a particular memory threshold or a large corpus.
        for (row, &(_, text)) in docs.iter().enumerate() {
            writer
                .add_document(tantivy::doc!(body=>text,source=>row as u64))
                .unwrap();
            if row != 2 {
                writer.commit().unwrap();
            }
        }
        writer.wait_merging_threads().unwrap();
        assert_eq!(index.searchable_segment_metas().unwrap().len(), 3);
        let blocks = seal::blocks(&index, &dir, "default", &docs, &[1; 4]).unwrap();
        attach_extensions(&graph(), blocks).unwrap()
    };
    let a = build();
    let b = build();
    assert_eq!(a.contents, b.contents);
    let index = TextIndex::open(&a).unwrap();
    for (row, &(_, text)) in docs.iter().enumerate() {
        assert_eq!(index.document(row as u32).unwrap(), text);
        let hits = index.candidates(&tokenize(text), |_, _| true).unwrap();
        assert_eq!(hits.matches[0].source_row, row as u32);
    }
}

#[test]
fn registry_is_shareable_and_prevents_rebinding() {
    fn shareable<T: Clone + Send + Sync>() {}
    shareable::<TextAnalyzerRegistry>();
    let mut registry = TextAnalyzerRegistry::new();
    let default = AnalyzerSpec::default_spec();
    assert!(registry.register(default.clone(), raw).is_err());
    let mut builtin = registry.get(&default).unwrap();
    assert_eq!(tokenize_with(&mut builtin, "A.B"), ["a", "b"]);
    registry.register(spec(0), raw).unwrap();
    assert!(registry.register(spec(0), analyzer).is_err());
    let mut custom = registry.clone().get(&spec(0)).unwrap();
    assert_eq!(tokenize_with(&mut custom, "A.B"), ["A.B"]);

    for name in [
        "",
        "UPPER",
        "é",
        "a/b",
        "a b",
        "a@b",
        "default",
        &"x".repeat(65),
    ] {
        let invalid = AnalyzerSpec {
            profile: name.into(),
            epoch: 1,
        };
        assert!(matches!(invalid.validate(), Err(Invalid(_))));
        assert!(registry.register(invalid.clone(), raw).is_err());
        assert!(registry.get(&invalid).is_err());
        assert!(build_text_blocks_with_analyzer(0, &[], &invalid, raw()).is_err());
    }
    let longest = AnalyzerSpec {
        profile: "x".repeat(64),
        epoch: u32::MAX,
    };
    assert_eq!(
        AnalyzerSpec::decode(&longest.encode().unwrap()).unwrap(),
        longest
    );
}

#[test]
fn custom_registry_and_schema_require_the_same_epoch() {
    let docs = [(LocalOrdinal(0), "A.B")];
    let mut blocks = build_text_blocks_with_analyzer(1, &docs, &spec(1), raw()).unwrap();
    let graph = graph();
    let segment = attach_extensions(&graph, blocks.clone()).unwrap();
    let reader = SegmentReader::open(&segment).unwrap();
    assert_ne!(reader.header().capabilities & TEXT_CUSTOM_ANALYZER, 0);
    let ta = reader.extension(ExtensionBlock::TEXT_ANALYZER).unwrap();
    assert_eq!(ta.count, 1);
    assert_eq!(&ta.bytes[..], b"TA01\0\0\0\x0draw.v2_test-1\0\0\0\x01");
    assert!(matches!(TextIndex::open(&segment), Err(Invalid(_))));
    let mut registry = TextAnalyzerRegistry::new();
    registry.register(spec(2), raw).unwrap();
    assert!(matches!(
        TextIndex::open_with_registry(&segment, &registry),
        Err(Invalid(_))
    ));
    registry.register(spec(1), raw).unwrap();
    let index = TextIndex::open_with_registry(&segment, &registry).unwrap();
    assert_eq!(index.analyzer_spec(), &spec(1));
    let hits = index.candidates(&["A.B".into()], |_, _| true).unwrap();
    assert_eq!(hits.stats.tokens, 1);
    assert_eq!(hits.stats.document_frequencies, [1]);
    *blocks.last_mut().unwrap() = spec(2).encode().unwrap();
    let swapped = attach_extensions(&graph, blocks).unwrap();
    assert!(matches!(
        TextIndex::open_with_registry(&swapped, &registry),
        Err(Invalid("unexpected Tantivy schema"))
    ));
    assert!(TextIndex::open_for_validation(&swapped).is_err());
}

#[test]
fn malformed_ta01_rejected_even_with_valid_segment_checksums() {
    let graph = graph();
    let blocks = build_text_blocks_with_analyzer(1, &[], &spec(1), raw()).unwrap();
    let ta = blocks.last().unwrap();
    let mut registry = TextAnalyzerRegistry::new();
    registry.register(spec(1), raw).unwrap();
    for (count, bytes) in [
        (1, b"TB01\0\0\0\x0draw.v2_test-1\0\0\0\x01".to_vec()),
        (1, b"TA01\0\0\0\x0dRaw.v2_test-1\0\0\0\x01".to_vec()),
        (1, b"TA01\0\0\0\x07default\0\0\0\0".to_vec()),
        (1, b"TA01\0\0\0\0\0\0\0\x01".to_vec()),
        (1, b"TA01\xff\xff\xff\xff".to_vec()),
        (1, ta.bytes[..ta.bytes.len() - 1].to_vec()),
        (1, [&ta.bytes[..], b"\0"].concat()),
        (2, ta.bytes.to_vec()),
    ] {
        let mut changed = blocks.clone();
        let metadata = changed.last_mut().unwrap();
        metadata.count = count;
        metadata.bytes = bytes.into();
        assert!(matches!(AnalyzerSpec::decode(metadata), Err(Invalid(_))));
        let segment = attach_extensions(&graph, changed).unwrap();
        assert!(TextIndex::open_with_registry(&segment, &registry).is_err());
        assert!(TextIndex::open_for_validation(&segment).is_err());
    }
}

#[test]
fn custom_oversize_terms_are_dropped_on_both_paths() {
    let oversize = "a".repeat(MAX_TOKEN_LEN + 1);
    let docs = [(LocalOrdinal(0), oversize.as_str())];
    let mut registry = TextAnalyzerRegistry::new();
    registry.register(spec(1), raw).unwrap();
    let blocks = build_text_blocks_with_analyzer(1, &docs, &spec(1), raw()).unwrap();
    let segment = attach_extensions(&graph(), blocks).unwrap();
    let index = TextIndex::open_with_registry(&segment, &registry).unwrap();
    let mut analyzer = registry.get(&spec(1)).unwrap();
    assert!(tokenize_with(&mut analyzer, &oversize).is_empty());
    let terms = tokenize_with(&mut analyzer, "a");
    let sealed = index.candidates(&terms, |_, _| true).unwrap();
    let mut hot = TextCandidates::new(terms.len());
    hot.push_hot_with_analyzer(0, &oversize, &terms, &mut analyzer)
        .unwrap();
    assert_eq!(hot.stats.tokens, 0);
    assert_eq!(sealed.stats.tokens, 0);
    assert_eq!(sealed.stats.documents, hot.stats.documents);
    assert_eq!(
        sealed.stats.document_frequencies,
        hot.stats.document_frequencies
    );
}
