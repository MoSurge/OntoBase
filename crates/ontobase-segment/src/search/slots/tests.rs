use super::*;
use crate::{
    attach_extensions, encode_segment,
    vector::{
        SearchBudget,
        v3::{DenseSearchOptions, SlotField, SlotRow},
    },
};
use ontobase_id::EntityId;

const TENANT: TenantId = TenantId(17);
const P: PredId = PredId::new(43);
const FORMAT: FieldFormat = FieldFormat::Dense {
    dim: 2,
    bit_width: 5,
    metric: VectorMetric::SquaredL2,
};

fn field(i: u64, dist: f32) -> FieldChange {
    let s = NodeId::Entity(EntityId::new(TENANT.0, i).unwrap());
    FieldChange {
        model_id: 1,
        format: FORMAT,
        value: Some(FieldValue::Dense([dist, 0.].into())),
        fact: FactRecord {
            handle: FactHandle {
                tenant: TENANT,
                id: FactId::new(TENANT.0, i).unwrap(),
                kind: FactKind::Stated,
                trust: TrustTier::ExternalUntrusted,
                namespace: "public".into(),
                policy_tags: Default::default(),
            },
            subject: s,
            predicate: P,
            object: EncodedValue::node(s),
            valid: ValidInterval::new(TimestampNs(0), None).unwrap(),
            confidence: Confidence::from_bits(0x3c00).unwrap(),
            props_ref: None,
        },
    }
}

fn part(versions: Vec<FieldChange>, allowed: &[u32]) -> Part {
    let spec = v3::SlotSpec::new(P, 1, FORMAT, None).unwrap();
    let graph = encode_segment(
        TENANT,
        &versions
            .iter()
            .map(|v| (v.fact.subject, true))
            .collect::<Vec<_>>(),
        &[],
    )
    .unwrap();
    let rows = versions
        .iter()
        .enumerate()
        .map(|(i, change)| SlotRow {
            ordinal: LocalOrdinal(i as u32),
            change,
        })
        .collect();
    let segment = attach_extensions(
        &graph,
        v3::encode_slots(
            TENANT,
            versions.len() as u32,
            &[SlotField { spec: &spec, rows }],
        )
        .unwrap(),
    )
    .unwrap();
    let reader = SegmentReader::open(&segment).unwrap();
    let slots = v3::SlotIndex::open(&reader).unwrap();
    let key = (P, 1, Modality::Dense);
    Part {
        slots,
        vectors: None,
        text: None,
        fields: SearchFields {
            vectors: BTreeMap::from([(key, versions)]),
            texts: Vec::new(),
        },
        vector_mask: BTreeMap::from([(key, allowed.iter().copied().collect())]),
        text_mask: RoaringBitmap::new(),
    }
}

#[test]
fn vector_only_addition_keeps_the_existing_text_layout_and_witnesses() {
    let row = field(1, 0.);
    let graph = encode_segment(TENANT, &[(row.fact.subject, true)], &[]).unwrap();
    let docs = [ontobase_traits::FieldChange {
        fact: row.fact.clone(),
        model_id: 2,
        format: ontobase_traits::FieldFormat::Text,
        value: Some(ontobase_traits::FieldValue::Text("Keep this index".into())),
    }];
    let slots = BTreeMap::from([(
        (P, 1, Modality::Dense),
        v3::SlotSpec::new(P, 1, FORMAT, None).unwrap(),
    )]);
    let spec = crate::text::AnalyzerSpec {
        profile: "exact".into(),
        epoch: 1,
    };
    let custom = crate::search_fields::seal_with_analyzer(
        graph.clone(),
        &docs,
        &spec,
        tantivy::tokenizer::TextAnalyzer::from(tantivy::tokenizer::RawTokenizer::default()),
    )
    .unwrap();
    let default = crate::search_fields::seal(graph, &docs).unwrap();
    for (sealed, last) in [(default, 0x183), (custom, 0x184)] {
        let extended =
            crate::search_fields_v2::seal(sealed.clone(), std::slice::from_ref(&row), &slots)
                .unwrap();
        crate::verify(&extended).unwrap();
        let before = SegmentReader::open(&sealed).unwrap();
        let after = SegmentReader::open(&extended).unwrap();
        assert!(v3::SlotIndex::open(&after).unwrap().is_some());
        assert_eq!(after.extension(0x184).is_some(), last == 0x184);
        for kind in 0x180..=last {
            let original = before.extension(kind).unwrap();
            let retained = after.extension(kind).unwrap();
            assert_eq!(retained.kind, original.kind);
            assert_eq!(retained.count, original.count);
            assert_eq!(retained.bytes, original.bytes);
        }
    }
}

#[test]
fn dense_modes_apply_one_budget_and_global_ties_after_visibility_and_l0_suppression() {
    // As in SnapshotSearch::open, row 1 was superseded by L0, row 2 is hidden.
    let pinned = SnapshotSearch {
        analyzers: Default::default(),
        snapshot: SnapshotView {
            branch: BranchName {
                tenant: TENANT,
                name: "main".into(),
            },
            commit: CommitEpoch(11),
            valid_at: None,
        },
        parts: vec![
            part(
                vec![
                    field(1, 0.),
                    field(2, 0.),
                    field(3, 2.),
                    field(4, 2.),
                    field(5, 2.),
                ],
                &[2, 3, 4],
            ),
            part(vec![field(6, 1.), field(7, 2.)], &[0, 1]),
        ],
        hot: vec![field(1, 10.), field(8, 1.)],
        visible: HitIntervals::History(BTreeMap::from([(
            field_key(&field(8, 1.)),
            vec![ValidInterval::new(TimestampNs(7), Some(TimestampNs(9))).unwrap()],
        )])),
    };
    let query = FieldValue::Dense([0., 0.].into());
    let search = |mode| pinned.dense_with_options(P, 1, FORMAT, &query, 3, mode);
    let budget = SearchBudget {
        max_links: 0,
        max_scores: 7,
        max_rerank: 7,
    };
    let exact = search(DenseSearchOptions::Exact(budget)).unwrap();
    let high = search(DenseSearchOptions::HighRecall(SearchBudget {
        max_rerank: 3,
        ..budget
    }))
    .unwrap();
    for result in [exact, high] {
        assert_eq!(
            result.iter().map(|v| v.fact.subject).collect::<Vec<_>>(),
            [6, 8, 3].map(|i| field(i, 0.).fact.subject)
        );
        assert_eq!(result[1].fact.valid.start(), TimestampNs(7));
        assert_eq!(result[1].fact.valid.end(), Some(TimestampNs(9)));
        assert_eq!(result[1].fact.handle.trust, TrustTier::ExternalUntrusted);
    }
    let too_small = SearchBudget {
        max_scores: 6,
        ..budget
    };
    assert!(search(DenseSearchOptions::Exact(too_small)).is_err());
    assert!(search(DenseSearchOptions::HighRecall(too_small)).is_err());
}
