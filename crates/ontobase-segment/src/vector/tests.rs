use super::*;
use crate::{attach_extensions, encode_segment};
use ontobase_id::EntityId;
use ontobase_traits::{NodeId, RoaringBitmap, TenantId};
#[path = "nibble_tests.rs"]
mod nibble_tests;
#[path = "recall_tests.rs"]
mod recall_tests;

struct Random(u64);
impl Random {
    fn bits(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn next(&mut self) -> f32 {
        ((self.bits() >> 40) as f32) * (2.0 / (1 << 24) as f32) - 1.0
    }
}

fn spec(dim: usize, bits: u8) -> VectorSpec {
    VectorSpec {
        predicate: PredId::new(0xaabbccdd),
        model_id: 13,
        dim: dim as u32,
        bit_width: bits,
        metric: VectorMetric::SquaredL2,
    }
}

#[test]
fn quantized_distances_agree_bit_for_bit_for_four_code_widths_and_tail_lanes() {
    let mut rng = Random(65);
    for dim in [1, 3, 8, 17, 63, 128, 224, 1024] {
        let rotation = quant::Rotation::new(dim, 811);
        let mut rotated = vec![];
        let q = (0..dim).map(|_| rng.next()).collect::<Vec<_>>();
        rotation.apply(&q, &mut rotated);
        let query = quant::Query::new(&rotated);
        for bits in 1..=4 {
            for _ in 0..16 {
                let x = (0..dim).map(|_| rng.next()).collect::<Vec<_>>();
                let bytes = x.iter().flat_map(|n| n.to_be_bytes()).collect::<Vec<_>>();
                assert_eq!(
                    squared_l2(&x, &q).unwrap().to_bits(),
                    kernels::l2(&bytes, &q).to_bits()
                );
                rotation.apply(&x, &mut rotated);
                let mut code = vec![];
                let (norm, factor) = quant::encode(&rotated, bits, &mut code, &mut vec![]);
                let a = query.estimate(&code, bits, norm, factor, true);
                let b = query.estimate(&code, bits, norm, factor, false);
                assert_eq!(a.to_bits(), b.to_bits());
                assert!((norm - x.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>()).abs() < 1e-7);
                let self_est =
                    quant::Query::new(&rotated).estimate(&code, bits, norm, factor, true);
                assert!(self_est.abs() < 1e-4 * norm.max(1.0));
            }
        }
    }
}

#[test]
fn acorn_crosses_an_invisible_bridge_and_honors_work_limits() {
    assert_eq!(SearchRoute::for_mask(7999, 1_000_000), SearchRoute::Direct);
    assert_eq!(SearchRoute::for_mask(8000, 1_000_000), SearchRoute::Acorn1);
    assert_eq!(
        SearchRoute::for_mask(250_000, 1_000_000),
        SearchRoute::Acorn1
    );
    assert_eq!(
        SearchRoute::for_mask(250_001, 1_000_000),
        SearchRoute::MaskedWalk
    );
    let n = 10000;
    let target = 2499;
    let bridge = 8900;
    let rows = (0..n)
        .map(|i| VectorRow {
            ordinal: LocalOrdinal(i),
            valid_start: TimestampNs(0),
            values: if i == target { &[0.0] } else { &[1.0] },
        })
        .collect();
    let blocks = encode_fields(
        n,
        &[VectorField {
            spec: spec(1, 1),
            rows,
        }],
    )
    .unwrap();
    let [mut meta, rows, codes, mut nav, raw]: [Block; 5] = blocks.try_into().unwrap();
    // Keep the rev-1 fixed-width fixture independent of current build routing.
    let mut descriptor = meta.bytes.to_vec();
    descriptor[15] = 1;
    meta.bytes = descriptor.into();
    // Every starter reaches only the invisible bridge. Its second hop is
    // the unique exact nearest neighbor, outside the 16 deterministic entries.
    nav.bytes = (0..n)
        .flat_map(|i| {
            let dest = if i == bridge { target } else { bridge };
            std::iter::repeat_n(dest.to_be_bytes(), DEGREE).flatten()
        })
        .collect::<Vec<_>>()
        .into();
    let index = VectorIndex::decode(n, meta, [rows, codes, nav, raw]).unwrap();
    let f = index.fields().next().unwrap();
    let mask = RoaringBitmap::from_iter(0..2500);
    let work = SearchBudget {
        max_scores: 17,
        max_links: 17,
        max_rerank: 3,
    };
    let result = f.search(&[0.0], &mask, 1, work).unwrap();
    assert_eq!(
        (result.route, result.scored, result.links),
        (SearchRoute::Acorn1, 17, 17)
    );
    assert_eq!(result.hits, [(target, 0.)]);
    let result = f
        .search(
            &[0.0],
            &mask,
            1,
            SearchBudget {
                max_links: 16,
                ..work
            },
        )
        .unwrap();
    assert_ne!(result.hits[0].0, target);
}

#[test]
fn selectivity_counts_distinct_visible_nodes_in_the_segment() {
    let n = 2000;
    for (nodes, distinct) in [(1_000_000, true), (5000, false)] {
        let rows = (0..n)
            .map(|i| VectorRow {
                ordinal: LocalOrdinal(if distinct { i } else { 0 }),
                valid_start: TimestampNs(i64::from(i)),
                values: &[1.0],
            })
            .collect();
        let blocks = encode_fields(
            nodes,
            &[VectorField {
                spec: spec(1, 1),
                rows,
            }],
        )
        .unwrap();
        let [meta, rows, codes, nav, raw]: [Block; 5] = blocks.try_into().unwrap();
        let index = VectorIndex::decode(nodes, meta, [rows, codes, nav, raw]).unwrap();
        index.validate().unwrap();
        let field = index.fields().next().unwrap();
        assert_eq!(
            field
                .search(
                    &[0.],
                    &RoaringBitmap::from_iter(0..n),
                    1,
                    SearchBudget::default()
                )
                .unwrap()
                .route,
            SearchRoute::Direct
        );
    }
}

#[test]
fn multiple_fields_historical_rows_exact_mask_and_structural_validation() {
    let nodes: Vec<_> = (0..4)
        .map(|i| (NodeId::Entity(EntityId::new(0, i).unwrap()), i != 2))
        .collect();
    let graph = encode_segment(TenantId(2), &nodes, &[]).unwrap();
    let a = spec(3, 1);
    let b = VectorSpec {
        model_id: 19,
        bit_width: 3,
        ..a
    };
    let rows = || {
        vec![
            VectorRow {
                ordinal: LocalOrdinal(0),
                valid_start: TimestampNs(-1),
                values: &[0., 0., 0.],
            },
            VectorRow {
                ordinal: LocalOrdinal(0),
                valid_start: TimestampNs(3),
                values: &[1., 1., 1.],
            },
            VectorRow {
                ordinal: LocalOrdinal(2),
                valid_start: TimestampNs(0),
                values: &[0., 0., 0.],
            },
            VectorRow {
                ordinal: LocalOrdinal(3),
                valid_start: TimestampNs(0),
                values: &[2., 3., 4.],
            },
        ]
    };
    let blocks = encode_fields(
        4,
        &[
            VectorField {
                spec: b,
                rows: rows(),
            },
            VectorField {
                spec: a,
                rows: rows(),
            },
        ],
    )
    .unwrap();
    let segment = attach_extensions(&graph, blocks.clone()).unwrap();
    let reader = SegmentReader::open(&segment).unwrap();
    let index = VectorIndex::open(&reader).unwrap().unwrap();
    index.validate().unwrap();
    assert_eq!(index.fields().count(), 2);
    for field in index.fields() {
        assert_eq!(
            field.identity(1).unwrap(),
            (LocalOrdinal(0), TimestampNs(3))
        );
        assert_eq!(field.values(3).unwrap(), [2., 3., 4.]);
        let visible = RoaringBitmap::from_iter([1, 3]);
        assert_eq!(
            field
                .search(&[0.; 3], &visible, 5, SearchBudget::default())
                .unwrap()
                .hits,
            [(1, 3.), (3, 29.)]
        );
        assert!(
            field
                .search(&[f32::NAN; 3], &visible, 5, SearchBudget::default())
                .is_err()
        );
        assert!(
            field
                .search(
                    &[0.; 3],
                    &RoaringBitmap::from_iter([4]),
                    1,
                    SearchBudget::default()
                )
                .is_err()
        );
    }
    let mut corrupt: [Block; 5] = blocks.try_into().unwrap();
    let mut invalid = corrupt[3].bytes.to_vec();
    invalid[..4].copy_from_slice(&444u32.to_be_bytes());
    corrupt[3].bytes = invalid.into();
    let [meta, rows, codes, nav, raw] = corrupt;
    assert!(
        VectorIndex::decode(4, meta, [rows, codes, nav, raw])
            .unwrap()
            .validate()
            .is_err()
    );
}
