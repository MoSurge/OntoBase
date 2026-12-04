use super::*;
use crate::{attach_extensions, encode_segment, verify};
use ontobase_id::EntityId;
use ontobase_traits::{
    Confidence, EncodedValue, FactHandle, FactId, FactKind, FactRecord, NodeId, PolicyTagSet,
    TrustTier, ValidInterval,
};
use std::sync::Arc;
fn node(i: u32) -> NodeId {
    NodeId::Entity(EntityId::new(1, u64::from(i)).unwrap())
}
fn field(spec: &SlotSpec, i: u32, v: FieldValue) -> FieldChange {
    FieldChange {
        fact: FactRecord {
            subject: node(i),
            predicate: spec.predicate,
            object: EncodedValue::node(node(i)),
            handle: FactHandle {
                id: FactId::new(1, u64::from(i)).unwrap(),
                tenant: TenantId(1),
                kind: FactKind::Stated,
                trust: TrustTier::ExternalUntrusted,
                namespace: "passages".into(),
                policy_tags: Arc::new(PolicyTagSet::default()),
            },
            valid: ValidInterval::new(TimestampNs(-5), None).unwrap(),
            confidence: Confidence::from_bits(0x3800).unwrap(),
            props_ref: None,
        },
        model_id: spec.model_id,
        format: spec.format,
        value: Some(v),
    }
}
fn dense(values: &[f32]) -> FieldValue {
    FieldValue::Dense(Arc::from(values))
}
fn multi(vals: &[&[f32]]) -> FieldValue {
    FieldValue::MultiVector(vals.iter().map(|&v| Arc::from(v)).collect())
}
fn slot(format: FieldFormat) -> SlotSpec {
    SlotSpec::new(PredId::new(7), 1, format, None).unwrap()
}
#[test]
fn nine_planes_handle_zero_and_maximum_dimension_without_overflow() {
    let n = 65536;
    let x = (0..n)
        .map(|i| ((i % 37) as f64 - 18.) / 18.)
        .collect::<Vec<_>>();
    let q = quant::Query::new(&x);
    let zeros = quant::Query::new(&vec![0.; n]);
    for bits in 1..=9 {
        let mut bytes = Vec::new();
        let mut scratch = Vec::new();
        let (norm, factor) = quant::encode(&x, bits, &mut bytes, &mut scratch);
        assert!(norm > 0. && factor.is_finite() && factor > 0.);
        assert_eq!(bytes.len(), n * usize::from(bits) / 8);
        if bits == 9 {
            assert!(scratch.iter().any(|&c| c > 255));
        }
        assert_eq!(
            q.dot(&bytes, bits, factor, true).to_bits(),
            q.dot(&bytes, bits, factor, false).to_bits()
        );
        assert_eq!(zeros.dot(&bytes, bits, factor, true), 0.);
        bytes.clear();
        let (norm, f) = quant::encode(&vec![0.; n], bits, &mut bytes, &mut scratch);
        assert_eq!((norm, f), (0., 0.));
        assert_eq!(q.dot(&bytes, bits, f, true), 0.);
        assert_eq!(zeros.estimate(&bytes, bits, norm, f, true), 0.);
        assert!(q.estimate(&bytes, bits, norm, f, true) > 0.);
    }
}
#[test]
fn packed_planes_and_metric_estimates_match_scalar_across_odd_dimensions() {
    let mut rng = 42u64;
    let mut coordinate = || {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((rng >> 40) as f32 * (2.0 / (1u32 << 24) as f32)) - 1.0
    };
    let samples = [7usize, 31, 65, 129]
        .into_iter()
        .flat_map(|dim| (0..8).map(move |_| dim))
        .map(|dim| {
            let q: Vec<_> = (0..dim).map(|_| coordinate()).collect();
            let v: Vec<_> = (0..dim).map(|_| coordinate()).collect();
            (dim, dense(&q), dense(&v))
        })
        .collect::<Vec<_>>();
    for metric in [
        VectorMetric::SquaredL2,
        VectorMetric::Cosine,
        VectorMetric::InnerProduct,
    ] {
        for bits in 1..=9 {
            let mut sum = 0.0;
            let mut max = 0.0f64;
            for (dim, query, value) in &samples {
                let s = slot(FieldFormat::Dense {
                    dim: *dim as u32,
                    bit_width: bits,
                    metric,
                });
                let q = PreparedCoarse::new(&s, query).unwrap();
                let estimate = q.estimate_hot(value).unwrap();
                let error = (estimate - exact_score(&s, query, value).unwrap()).abs();
                assert!(error.is_finite());
                sum += error;
                max = max.max(error);
                let coarse = s.coarse(value, false).unwrap();
                let mut rotated = Vec::new();
                quant::Rotation::new(*dim, s.rotation_seed).apply(&coarse, &mut rotated);
                let mut packed = Vec::new();
                let mut codes = Vec::new();
                let (norm, factor) = quant::encode(&rotated, bits, &mut packed, &mut codes);
                let plane_bytes = rotated.len() / 8;
                for (i, original) in codes.iter().enumerate() {
                    let decoded = (0..usize::from(bits)).fold(0u16, |acc, b| {
                        acc | (u16::from((packed[b * plane_bytes + i / 8] >> (i % 8)) & 1) << b)
                    });
                    assert_eq!(decoded, *original);
                }
                let mut query_rotated = Vec::new();
                quant::Rotation::new(*dim, s.rotation_seed)
                    .apply(&s.coarse(query, true).unwrap(), &mut query_rotated);
                let scalar = quant::Query::new(&query_rotated);
                let scalar_score = if metric == VectorMetric::SquaredL2 {
                    scalar.estimate(&packed, bits, norm, factor, false)
                } else {
                    scalar.dot(&packed, bits, factor, false)
                };
                assert_eq!(estimate.to_bits(), scalar_score.to_bits());
            }
            println!(
                "metric={metric:?} bits={bits} cases={} mean_abs_error={:.9} max_abs_error={max:.9}",
                samples.len(),
                sum / samples.len() as f64
            );
        }
    }
}
#[test]
fn slot_bytes_are_canonical_and_full_precision_reranks_distinct_metrics() {
    let ip = slot(FieldFormat::Dense {
        dim: 2,
        bit_width: 9,
        metric: VectorMetric::InnerProduct,
    });
    let cosine = SlotSpec::new(
        ip.predicate,
        2,
        FieldFormat::Dense {
            dim: 2,
            bit_width: 7,
            metric: VectorMetric::Cosine,
        },
        Some(1),
    )
    .unwrap();
    let mv = slot(FieldFormat::MultiVector {
        token_dim: 2,
        metric: VectorMetric::InnerProduct,
    });
    let bin = slot(FieldFormat::Binary {
        bits: 65,
        metric: VectorMetric::Tanimoto,
    });
    let specs = [&ip, &cosine, &mv, &bin];
    let binary = |w: u64| FieldValue::Binary([w.to_be_bytes(), 0u64.to_be_bytes()].concat().into());
    let entries = [
        vec![dense(&[0., 0.]), dense(&[1., 0.]), dense(&[10., 20.])],
        vec![dense(&[1., 1.]), dense(&[-1., 4.]), dense(&[1., 0.])],
        vec![
            multi(&[&[0., 0.]]),
            multi(&[&[-1., 0.], &[1., 0.]]),
            multi(&[&[1., 0.], &[0., 1.]]),
        ],
        vec![binary(0), binary(1), binary(3)],
    ];
    let mut changes = Vec::new();
    for (s, v) in specs.iter().zip(&entries) {
        changes.push(
            v.iter()
                .enumerate()
                .map(|(i, v)| field(s, i as u32, v.clone()))
                .collect::<Vec<_>>(),
        );
    }
    let fields = specs
        .iter()
        .zip(&changes)
        .map(|(spec, rows)| SlotField {
            spec,
            rows: rows
                .iter()
                .enumerate()
                .map(|(i, change)| SlotRow {
                    ordinal: LocalOrdinal(i as u32),
                    change,
                })
                .collect(),
        })
        .collect::<Vec<_>>();
    let tenant = TenantId(1);
    let graph = encode_segment(
        tenant,
        &[(node(0), true), (node(1), true), (node(2), true)],
        &[],
    )
    .unwrap();
    let blocks = encode_slots(tenant, 3, &fields).unwrap();
    let segment = attach_extensions(&graph, blocks.clone()).unwrap();
    verify(&segment).unwrap();
    let r = SegmentReader::open(&segment).unwrap();
    assert_eq!(r.header().capabilities, 0x17);
    let idx = SlotIndex::open(&r).unwrap().unwrap();
    for ((s, values), query) in specs.iter().zip(&entries).zip([
        dense(&[1., 0.]),
        dense(&[1., 0.]),
        multi(&[&[1., 0.], &[0., 1.]]),
        binary(0),
    ]) {
        let f = idx
            .field(s.predicate, s.model_id, s.format.modality())
            .unwrap();
        assert_eq!(
            f.spec.digest(),
            SlotSpec::from_definition(&s.canonical_definition())
                .unwrap()
                .digest()
        );
        let mask = (0..3u32).collect();
        let result = f.search(&query, &mask, 3, SearchBudget::default()).unwrap();
        let coarse = PreparedCoarse::new(s, &query).unwrap();
        for (row, score) in result.hits {
            let old = &values[row as usize];
            assert_eq!(&f.value(row).unwrap(), old);
            assert!((score - exact_score(s, &query, old).unwrap()).abs() < 1e-8);
            assert_eq!(
                coarse.estimate(f, row).unwrap(),
                coarse.estimate_hot(old).unwrap()
            );
            assert_eq!(
                f.witness(row).unwrap().fact.handle.trust,
                TrustTier::ExternalUntrusted
            );
        }
    }
    assert!(cosine.validate_query(&dense(&[0., 2.])).is_err());
    assert!(cosine.validate_query(&dense(&[0., 0.])).is_err());
    assert_eq!(
        PreparedCoarse::new(&mv, &multi(&[&[0., 0.]]))
            .unwrap()
            .estimate_hot(&multi(&[&[0., 0.]]))
            .unwrap(),
        0.
    );
    let mut corrupt = blocks;
    let mut bad = corrupt[1].bytes.to_vec();
    bad[32..40].copy_from_slice(&u64::MAX.to_be_bytes());
    corrupt[1].bytes = bad.into();
    assert!(verify(&attach_extensions(&graph, corrupt).unwrap()).is_err());
}

#[test]
fn asymmetric_projection_fills_empty_buckets_from_first_nearest_original_token() {
    let base = slot(FieldFormat::MultiVector {
        token_dim: 2,
        metric: VectorMetric::InnerProduct,
    });
    let mut def = base.canonical_definition()[..28].to_vec();
    def[16..20].copy_from_slice(&2u32.to_be_bytes());
    for v in [1u32, 1, 1, 1] {
        def.extend(v.to_be_bytes());
    }
    def.extend(42u64.to_be_bytes());
    def.resize(28 + 64, 0);
    for coefficient in [1f32, 0., 1., 0.] {
        def.extend(coefficient.to_be_bytes());
    }
    let s = SlotSpec::from_definition(&def).unwrap();
    let d = multi(&[&[2., 0.], &[4., 0.]]);
    assert_eq!(s.coarse(&d, true).unwrap(), [0., 6.]);
    assert_eq!(s.coarse(&d, false).unwrap(), [2., 3.]);
    let reversed = multi(&[&[4., 0.], &[2., 0.]]);
    assert_eq!(s.coarse(&reversed, false).unwrap(), [4., 3.]);
    let query = multi(&[&[-1., 0.], &[3., 0.]]);
    assert_eq!(s.coarse(&query, true).unwrap(), [-1., 3.]);
    assert_eq!(exact_score(&s, &query, &d).unwrap(), 10.);
}
#[test]
fn opposite_nonzero_tokens_produce_exactly_zero_fde_and_finite_estimates() {
    // One partition and an identity projection make the cancellation exact in both roles.
    let s = slot(FieldFormat::MultiVector {
        token_dim: 2,
        metric: VectorMetric::InnerProduct,
    });
    let mut def = s.canonical_definition()[..28].to_vec();
    def[16..20].copy_from_slice(&2u32.to_be_bytes());
    for v in [1u32, 0, 2, 1] {
        def.extend(v.to_be_bytes());
    }
    def.extend(42u64.to_be_bytes());
    def.resize(28 + 64, 0);
    for x in [1.0f32, 0., 0., 1.] {
        def.extend(x.to_be_bytes());
    }
    let s = SlotSpec::from_definition(&def).unwrap();
    let cancel = multi(&[&[1., 2.], &[-1., -2.]]);
    assert_eq!(s.coarse(&cancel, false).unwrap(), [0., 0.]);
    assert_eq!(s.coarse(&cancel, true).unwrap(), [0., 0.]);
    let query = multi(&[&[1., 2.]]);
    assert_eq!(
        PreparedCoarse::new(&s, &query)
            .unwrap()
            .estimate_hot(&cancel)
            .unwrap(),
        0.
    );
    assert_eq!(
        PreparedCoarse::new(&s, &cancel)
            .unwrap()
            .estimate_hot(&query)
            .unwrap(),
        0.
    );
    assert_eq!(exact_score(&s, &query, &cancel).unwrap(), 5.);
    let vals = [field(&s, 0, cancel.clone()), field(&s, 1, cancel)];
    let fields = [SlotField {
        spec: &s,
        rows: vals
            .iter()
            .enumerate()
            .map(|(i, f)| SlotRow {
                ordinal: LocalOrdinal(i as u32),
                change: f,
            })
            .collect(),
    }];
    let tenant = TenantId(1);
    let graph = encode_segment(tenant, &[(node(0), true), (node(1), true)], &[]).unwrap();
    let seg = attach_extensions(&graph, encode_slots(tenant, 2, &fields).unwrap()).unwrap();
    verify(&seg).unwrap();
    let reader = SegmentReader::open(&seg).unwrap();
    let index = SlotIndex::open(&reader).unwrap().unwrap();
    let slot = index.fields().next().unwrap();
    let mask = (0..2u32).collect();
    let coarse = slot
        .candidates(&query, &mask, 2, SearchBudget::default())
        .unwrap();
    assert_eq!(coarse.hits, [(0, 0.), (1, 0.)]);
    let zero = slot
        .candidates(
            &multi(&[&[1., 2.], &[-1., -2.]]),
            &mask,
            1,
            SearchBudget::default(),
        )
        .unwrap();
    assert_eq!((zero.hits, zero.scored), (vec![(0, 0.)], 0));
    let final_hits = slot
        .search(&query, &mask, 2, SearchBudget::default())
        .unwrap();
    assert_eq!(final_hits.hits, [(0, 5.), (1, 5.)]);
}

#[test]
fn binary_edges_and_bit_order_agree_with_independent_sets() {
    for bits in [1u32, 63, 64, 65, 127, 128, 129] {
        let values = |ids: &[u32]| {
            let mut words = vec![0u64; bits.div_ceil(64) as usize];
            for &i in ids {
                words[(i / 64) as usize] |= 1u64 << (i % 64);
            }
            FieldValue::Binary(words.into_iter().flat_map(u64::to_be_bytes).collect())
        };
        let a = vec![bits - 1];
        let b = if bits > 1 { vec![0] } else { vec![] };
        for metric in [VectorMetric::Hamming, VectorMetric::Tanimoto] {
            let s = slot(FieldFormat::Binary { bits, metric });
            let intersection = a.iter().filter(|v| b.contains(v)).count();
            let union = a.len() + b.len() - intersection;
            let expected = if metric == VectorMetric::Hamming {
                (union - intersection) as f64
            } else {
                intersection as f64 / union as f64
            };
            assert_eq!(exact_score(&s, &values(&a), &values(&b)).unwrap(), expected);
            assert_eq!(
                exact_score(&s, &values(&[]), &values(&[])).unwrap(),
                f64::from(metric == VectorMetric::Tanimoto)
            );
            if bits % 64 != 0 {
                let mut tail = vec![0; bits.div_ceil(64) as usize * 8];
                let off = tail.len() - 8;
                tail[off..].copy_from_slice(&(1u64 << (bits % 64)).to_be_bytes());
                assert!(s.validate_query(&FieldValue::Binary(tail.into())).is_err());
            }
        }
    }
}
#[test]
fn reject_mixed_capabilities_and_digest_correct_misbinding() {
    let tenant = TenantId(1);
    let s = slot(FieldFormat::Dense {
        dim: 2,
        bit_width: 5,
        metric: VectorMetric::SquaredL2,
    });
    // Ordinal 0 belongs to node 0, while this otherwise valid fact claims node 1.
    let change = field(&s, 1, dense(&[0., 2.]));
    let fields = [SlotField {
        spec: &s,
        rows: vec![SlotRow {
            ordinal: LocalOrdinal(0),
            change: &change,
        }],
    }];
    let graph = encode_segment(tenant, &[(node(0), true), (node(1), true)], &[]).unwrap();
    let blocks = encode_slots(tenant, 2, &fields).unwrap();
    let segment = attach_extensions(&graph, blocks.clone()).unwrap();
    assert!(verify(&segment).is_err());
    let mut bad = blocks.clone();
    bad.pop();
    assert!(attach_extensions(&graph, bad).is_err());
    let mut mixed = blocks;
    mixed.push(ExtensionBlock {
        kind: 0x105,
        count: 0,
        bytes: Bytes::new(),
    });
    assert!(attach_extensions(&graph, mixed).is_err());
    assert!(crate::format::validate_groups(0x13, 0x110..=0x116).is_err());
    assert!(crate::format::validate_groups(0x37, 0x110..=0x116).is_err());
}
