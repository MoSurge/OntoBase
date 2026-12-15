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
fn explicit_dense_search_obeys_mask_ties_and_both_hard_budgets() {
    let tenant = TenantId(1);
    let nodes: Vec<_> = (0..97).map(|i| (node(i), true)).collect();
    let graph = encode_segment(tenant, &nodes, &[]).unwrap();
    let mask: RoaringBitmap = (0..97).step_by(2).collect();
    let q = dense(&[1., 0., -0.75]);
    for metric in [
        VectorMetric::SquaredL2,
        VectorMetric::Cosine,
        VectorMetric::InnerProduct,
    ] {
        let spec = slot(FieldFormat::Matryoshka {
            dim: 3,
            prefix_dim: 2,
            bit_width: 4,
            metric,
        });
        let changes: Vec<_> = (0..97)
            .map(|i| {
                let v = if i % 2 == 1 {
                    q.clone()
                } else {
                    dense(&[1., 0., (i % 10) as f32])
                };
                field(&spec, i, v)
            })
            .collect();
        let rows = changes
            .iter()
            .enumerate()
            .map(|(i, change)| SlotRow {
                ordinal: LocalOrdinal(i as u32),
                change,
            })
            .collect();
        let bytes = attach_extensions(
            &graph,
            encode_slots(tenant, 97, &[SlotField { spec: &spec, rows }]).unwrap(),
        )
        .unwrap();
        let reader = SegmentReader::open(&bytes).unwrap();
        let index = SlotIndex::open(&reader).unwrap().unwrap();
        let s = index.fields().next().unwrap();
        let mut expected: Vec<_> = mask.iter().map(|r| (r, s.exact(r, &q).unwrap())).collect();
        expected.sort_by(|a, b| {
            if metric == VectorMetric::SquaredL2 {
                a.1.total_cmp(&b.1)
            } else {
                b.1.total_cmp(&a.1)
            }
        });
        let budget = SearchBudget {
            max_scores: 49,
            max_rerank: 49,
            max_links: 0,
        };
        let short = SearchBudget {
            max_rerank: 16,
            ..budget
        };
        super::super::audit::take();
        let hit = s
            .search_with_options(&q, &mask, 10, DenseSearchOptions::HighRecall(short))
            .unwrap();
        let reads = super::super::audit::take();
        assert_eq!(
            (reads.codes, reads.raw, reads.edges, reads.centers),
            (49, 16, 0, 0)
        );
        assert_eq!((hit.scored, hit.links, hit.reranked), (49, 0, 16));
        assert!(hit.hits.iter().all(|(r, _)| mask.contains(*r) && *r < 32));
        let exact = s
            .search_with_options(&q, &mask, 10, DenseSearchOptions::Exact(budget))
            .unwrap();
        let reads = super::super::audit::take();
        assert_eq!((reads.codes, reads.raw), (0, 49));
        assert_eq!(exact.hits, expected[..10]);
        assert!(
            s.search_with_options(&q, &mask, 10, DenseSearchOptions::Exact(short))
                .is_err()
        );
        for mode in [
            DenseSearchOptions::HighRecall(SearchBudget {
                max_scores: 48,
                ..short
            }),
            DenseSearchOptions::Exact(SearchBudget {
                max_scores: 48,
                ..budget
            }),
        ] {
            assert!(s.search_with_options(&q, &mask, 1, mode).is_err());
            assert!(
                s.search_with_options(&q, &mask, 0, mode)
                    .unwrap()
                    .hits
                    .is_empty()
            );
            assert!(
                s.search_with_options(&q, &RoaringBitmap::new(), 1, mode)
                    .unwrap()
                    .hits
                    .is_empty()
            );
            assert!(
                s.search_with_options(&q, &[97].into_iter().collect(), 1, mode)
                    .is_err()
            );
        }
        let reads = super::super::audit::take();
        assert_eq!((reads.codes, reads.raw), (0, 0));
    }
}

#[test]
fn nibble_batch_candidates_preserve_sparse_mask_tail_scores_and_ties() {
    let tenant = TenantId(1);
    let nodes: Vec<_> = (0..97).map(|i| (node(i), true)).collect();
    let graph = encode_segment(tenant, &nodes, &[]).unwrap();
    let mask: RoaringBitmap = (0..97).step_by(2).collect();
    let q = dense(&[0.25; 17]);
    for metric in [VectorMetric::SquaredL2, VectorMetric::InnerProduct] {
        let spec = slot(FieldFormat::Dense {
            dim: 17,
            bit_width: 4,
            metric,
        });
        let changes: Vec<_> = (0..97)
            .map(|i| {
                let value = dense(&[f32::from((i % 8) as i16) - 4.; 17]);
                field(&spec, i, value)
            })
            .collect();
        let rows = changes
            .iter()
            .enumerate()
            .map(|(i, change)| SlotRow {
                ordinal: LocalOrdinal(i as u32),
                change,
            })
            .collect();
        let fields = [SlotField { spec: &spec, rows }];
        let seg = attach_extensions(&graph, encode_slots(tenant, 97, &fields).unwrap()).unwrap();
        let reader = SegmentReader::open(&seg).unwrap();
        let index = SlotIndex::open(&reader).unwrap().unwrap();
        let slot = index.fields().next().unwrap();
        let coarse = PreparedCoarse::new(&spec, &q).unwrap();
        let mut single: Vec<_> = mask
            .iter()
            .map(|row| (row, coarse.estimate(slot, row).unwrap()))
            .collect();
        single.sort_by(|a, b| {
            let order = if metric == VectorMetric::SquaredL2 {
                a.1.total_cmp(&b.1)
            } else {
                b.1.total_cmp(&a.1)
            };
            order.then(a.0.cmp(&b.0))
        });
        for count in [1, 17, 32, 49] {
            super::super::audit::take();
            let hits = slot
                .candidates(&q, &mask, count, SearchBudget::default())
                .unwrap();
            let reads = super::super::audit::take();
            assert_eq!((reads.codes, reads.raw), (49, 0));
            assert_eq!((hits.scored, hits.reranked, hits.links), (49, 0, 0));
            for ((row, score), (want_row, want_score)) in hits.hits.iter().zip(&single) {
                assert_eq!((row, score.to_bits()), (want_row, want_score.to_bits()));
            }
            assert_eq!(hits.hits.len(), count);
        }
    }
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
fn muvera_profile_preserves_original_definitions_and_enforces_request_limits() {
    let format = FieldFormat::MultiVector {
        token_dim: 2,
        metric: VectorMetric::InnerProduct,
    };
    let original =
        SlotSpec::with_muvera(PredId::new(7), 1, format, MuveraConfig::REVISION_ONE).unwrap();
    assert_eq!(u32be(original.canonical(), 40).unwrap(), 1);
    assert_eq!(
        original.search_budget().max_rerank,
        SearchBudget::default().max_rerank
    );
    let active = SlotSpec::new(original.predicate, original.model_id, format, None).unwrap();
    assert_eq!(
        active.muvera_config(),
        Some(MuveraConfig {
            repeats: 16,
            hash_bits: 4,
            projection: 32,
            rerank: RerankPolicy {
                minimum: 172,
                per_mille: 170,
                maximum: 1536
            }
        })
    );
    assert_eq!(active.search_budget().max_rerank, 1536);
    assert_eq!(active.search_budget().max_scores, 8192);
    assert_eq!(active.search_budget().max_links, 65536);
    assert_eq!(
        [0, 50, 100, 500, 2500, 10000].map(|n| active.rerank_limit(n)),
        [0, 50, 100, 172, 425, 1536]
    );
    let config = MuveraConfig {
        repeats: 2,
        hash_bits: 1,
        projection: 4,
        rerank: RerankPolicy {
            minimum: 2,
            per_mille: 100,
            maximum: 5,
        },
    };
    let s = SlotSpec::with_muvera(original.predicate, original.model_id, format, config).unwrap();
    let def = s.canonical_definition();
    assert_eq!(u32be(&def, 40).unwrap(), 2);
    assert_eq!(u32be(&def, 52).unwrap(), 2);
    assert_eq!(u32be(&def, 56).unwrap(), 100);
    assert_eq!(u32be(&def, 60).unwrap(), 5);
    assert_ne!(s.digest(), original.digest());
    assert_eq!(s.index_dim, 16);
    assert_eq!(s.muvera_config(), Some(config));
    assert_eq!(
        SlotSpec::from_definition(&def)
            .unwrap()
            .canonical_definition(),
        def
    );
    for (visible, limit) in [
        (0, 0),
        (1, 1),
        (10, 2),
        (21, 3),
        (31, 4),
        (51, 5),
        (usize::MAX, 5),
    ] {
        assert_eq!(s.rerank_limit(visible), limit);
    }
    let mut old = def.clone();
    old[40..44].copy_from_slice(&1u32.to_be_bytes());
    old[52..92].fill(0);
    let imported = SlotSpec::from_definition(&old).unwrap();
    assert_eq!(imported.rerank_limit(200), 128);
    let sample = multi(&[&[1., 2.], &[-3., 4.]]);
    assert_eq!(
        s.coarse(&sample, false).unwrap(),
        imported.coarse(&sample, false).unwrap()
    );
    for (off, value) in [
        (40, 3u32),
        (52, 0),
        (56, 1001),
        (60, 1),
        (60, 65537),
        (64, 1),
    ] {
        let mut invalid = def.clone();
        invalid[off..off + 4].copy_from_slice(&value.to_be_bytes());
        assert!(SlotSpec::from_definition(&invalid).is_err());
    }
    let dense = FieldFormat::Dense {
        dim: 2,
        bit_width: 4,
        metric: VectorMetric::InnerProduct,
    };
    assert!(SlotSpec::with_muvera(s.predicate, s.model_id, dense, config).is_err());
    let invalid = MuveraConfig {
        repeats: u32::MAX,
        ..config
    };
    assert!(SlotSpec::with_muvera(s.predicate, s.model_id, format, invalid).is_err());
    let changes = (0..10)
        .map(|i| field(&s, i, multi(&[&[i as f32, 1.]])))
        .collect::<Vec<_>>();
    let rows = changes
        .iter()
        .enumerate()
        .map(|(i, change)| SlotRow {
            ordinal: LocalOrdinal(i as u32),
            change,
        })
        .collect();
    let tenant = TenantId(1);
    let nodes = (0..10).map(|i| (node(i), true)).collect::<Vec<_>>();
    let graph = encode_segment(tenant, &nodes, &[]).unwrap();
    let segment = attach_extensions(
        &graph,
        encode_slots(tenant, 10, &[SlotField { spec: &s, rows }]).unwrap(),
    )
    .unwrap();
    verify(&segment).unwrap();
    let reader = SegmentReader::open(&segment).unwrap();
    let index = SlotIndex::open(&reader).unwrap().unwrap();
    let slot = index.fields().next().unwrap();
    assert_eq!(slot.spec.muvera_config(), Some(config));
    assert_eq!(slot.spec.search_budget().max_rerank, 5);
    let mask = (0..10).collect();
    let query = multi(&[&[1., 0.]]);
    let mut budget = slot.spec.search_budget();
    let (res, shortlist) = slot
        .search_with_candidates(&query, &mask, 1, budget)
        .unwrap();
    assert_eq!(
        (res.scored, res.links, res.reranked, shortlist.len()),
        (10, 0, 2, 2)
    );
    assert!(slot.search(&query, &mask, 3, budget).is_err());
    budget.max_rerank = 1;
    assert_eq!(slot.search(&query, &mask, 1, budget).unwrap().reranked, 1);
    assert!(slot.search(&query, &mask, 2, budget).is_err());

    // Revision 1 historically honored an explicit k > 128 if the request
    // granted the corresponding number of raw reads. Its usual k=10
    // shortlist remains 128 even when the caller allows 256 reads.
    let n = 140;
    let vals = (0..n)
        .map(|i| field(&imported, i, multi(&[&[i as f32, 1.]])))
        .collect::<Vec<_>>();
    let rows = vals
        .iter()
        .enumerate()
        .map(|(i, change)| SlotRow {
            ordinal: LocalOrdinal(i as u32),
            change,
        })
        .collect();
    let nodes = (0..n).map(|i| (node(i), true)).collect::<Vec<_>>();
    let graph = encode_segment(tenant, &nodes, &[]).unwrap();
    let seg = attach_extensions(
        &graph,
        encode_slots(
            tenant,
            n,
            &[SlotField {
                spec: &imported,
                rows,
            }],
        )
        .unwrap(),
    )
    .unwrap();
    let r = SegmentReader::open(&seg).unwrap();
    let index = SlotIndex::open(&r).unwrap().unwrap();
    let legacy = index.fields().next().unwrap();
    let mask = (0..n).collect();
    assert_eq!(
        legacy
            .search(&query, &mask, 129, SearchBudget::default())
            .unwrap()
            .hits
            .len(),
        129
    );
    assert_eq!(
        legacy
            .search(&query, &mask, 10, SearchBudget::default())
            .unwrap()
            .reranked,
        128
    );
}
#[test]
fn measured_reads_match_the_accounted_code_prototype_edge_and_raw_budgets() {
    use super::super::audit;
    let format = FieldFormat::MultiVector {
        token_dim: 2,
        metric: VectorMetric::InnerProduct,
    };
    let s = SlotSpec::with_muvera(
        PredId::new(7),
        1,
        format,
        MuveraConfig {
            repeats: 1,
            hash_bits: 4,
            projection: 16,
            rerank: RerankPolicy {
                minimum: 10,
                per_mille: 20,
                maximum: 50,
            },
        },
    )
    .unwrap();
    let n = 2048;
    let changes = (0..n)
        .map(|i| field(&s, i, multi(&[&[(i % 7) as f32, (i % 11) as f32]])))
        .collect::<Vec<_>>();
    let rows = changes
        .iter()
        .enumerate()
        .map(|(i, change)| SlotRow {
            ordinal: LocalOrdinal(i as u32),
            change,
        })
        .collect();
    let tenant = TenantId(1);
    let nodes = (0..n).map(|i| (node(i), true)).collect::<Vec<_>>();
    let graph = encode_segment(tenant, &nodes, &[]).unwrap();
    let blocks = encode_slots(tenant, n, &[SlotField { spec: &s, rows }]).unwrap();
    let segment = attach_extensions(&graph, blocks.clone()).unwrap();
    verify(&segment).unwrap();
    let old = n as usize * super::super::DEGREE * 4
        + super::super::routing::Routing::encoded_size(n as usize).unwrap();
    let trailer = aligned(old).unwrap();
    let first = trailer + 64;
    let mut modifications = vec![
        (trailer + 7, 2),
        (first + 3, 1),
        (first + 7, 0),
        (first + 16, 1),
        (first + 64, 128),
    ];
    if old < trailer {
        modifications.push((old, 1));
    }
    let original = &blocks[3].bytes;
    let replace_navigation = |data: Bytes| {
        let mut revised = blocks.clone();
        let mut directory = revised[0].bytes.to_vec();
        // First slot descriptor: start and length of its 0x113 navigation block.
        let offset = 64 + 64 + 2 * 16 + 8;
        directory[offset..offset + 8].copy_from_slice(&(data.len() as u64).to_be_bytes());
        revised[0].bytes = directory.into();
        revised[3].bytes = data;
        attach_extensions(&graph, revised).unwrap()
    };
    for (at, value) in modifications {
        let mut bad = original.to_vec();
        bad[at] = value;
        assert!(
            verify(&replace_navigation(bad.into())).is_err(),
            "corruption offset={at}"
        );
    }
    let mut bad = original.to_vec();
    bad[first + 8..first + 16].copy_from_slice(&f64::NAN.to_be_bytes());
    assert!(verify(&replace_navigation(bad.into())).is_err());
    let mut duplicate = original.to_vec();
    let posting_base = old - n as usize * 4;
    duplicate.copy_within(posting_base..posting_base + 4, posting_base + 4);
    assert!(verify(&replace_navigation(duplicate.into())).is_err());
    assert!(verify(&replace_navigation(original.slice(..original.len() - 1))).is_err());
    // Existing parameter-revision-2 segments without an optional trailer
    // retain their original graph and complete posting permutation.
    verify(&replace_navigation(original.slice(..old))).unwrap();
    let reader = SegmentReader::open(&segment).unwrap();
    let index = SlotIndex::open(&reader).unwrap().unwrap();
    let slot = index.fields().next().unwrap();
    let mask = (0..n).collect();
    let q = multi(&[&[1., 2.]]);
    for ceiling in [n as usize, 512] {
        let budget = SearchBudget {
            max_scores: ceiling,
            max_links: 1024,
            max_rerank: 40,
        };
        audit::take();
        let res = slot.search(&q, &mask, 10, budget).unwrap();
        let read = audit::take();
        assert_eq!(read.codes + read.centers, res.scored);
        assert_eq!(read.centers, res.routing_scores);
        assert_eq!(read.edges, res.links);
        assert_eq!(read.raw, res.reranked);
        assert_eq!(read.raw, 40);
        assert!(read.codes + read.centers <= budget.max_scores && read.edges <= budget.max_links);
        if ceiling < n as usize {
            assert!(read.centers > 0 && read.edges > 0);
        } else {
            assert_eq!((read.codes, read.centers, read.edges), (n as usize, 0, 0));
        }
        println!(
            "max_scores={ceiling} code_reads={} centroid_scores={} decoded_edges={} raw_reads={}",
            read.codes, read.centers, read.edges, read.raw
        );
    }
}
#[test]
fn wide_fde_preserves_every_original_coefficient_and_scalar_reduction() {
    let raw = 3usize;
    let data = [
        [1.0f32, 0., -2.],
        [-4., 3., 1.],
        [0.5, -0.25, 0.125],
        [1., 0., -2.],
    ];
    let value = FieldValue::MultiVector(data.iter().map(|v| Arc::<[f32]>::from(&v[..])).collect());
    for projection in [32usize, 256] {
        let f = MuveraConfig {
            repeats: 1,
            hash_bits: 8,
            projection: projection as u32,
            rerank: RerankPolicy::default(),
        };
        let s = SlotSpec::with_muvera(
            PredId::new(1),
            1,
            FieldFormat::MultiVector {
                token_dim: raw as u32,
                metric: VectorMetric::InnerProduct,
            },
            f,
        )
        .unwrap();
        let definition = s.canonical_definition();
        let axes: Vec<_> = definition[92..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|v| f32::from_be_bytes(*v))
            .collect();
        let (planes, weights) = axes.split_at(8 * raw);
        let keys = data.map(|v| {
            planes
                .chunks_exact(raw)
                .enumerate()
                .fold(0usize, |bits, (j, axis)| {
                    let dot = v
                        .iter()
                        .zip(axis)
                        .map(|(&x, &y)| f64::from(x) * f64::from(y))
                        .sum::<f64>();
                    bits | ((dot > 0.) as usize) << j
                })
        });
        for query in [false, true] {
            let transformed = s.coarse(&value, query).unwrap();
            assert_eq!(transformed.len(), 256 * projection);
            for (b, result) in transformed.chunks_exact(projection).enumerate() {
                let members: Vec<_> = (0..data.len()).filter(|&i| keys[i] == b).collect();
                let coordinate = |i: usize| {
                    if members.is_empty() && !query {
                        let nearest = (0..data.len())
                            .min_by_key(|&i| (keys[i] ^ b).count_ones())
                            .unwrap();
                        return f64::from(data[nearest][i]);
                    }
                    let sum = members.iter().map(|&n| f64::from(data[n][i])).sum::<f64>();
                    if query || members.is_empty() {
                        sum
                    } else {
                        sum / members.len() as f64
                    }
                };
                let coords = [coordinate(0), coordinate(1), coordinate(2)];
                for (axis, &v) in weights.chunks_exact(raw).zip(result) {
                    let expected = coords
                        .iter()
                        .zip(axis)
                        .map(|(&x, &y)| x * f64::from(y))
                        .sum::<f64>() as f32;
                    assert_eq!(v, expected);
                }
            }
        }
        assert!(
            PreparedCoarse::new(&s, &value)
                .unwrap()
                .estimate_hot(&value)
                .unwrap()
                .is_finite()
        );
    }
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
