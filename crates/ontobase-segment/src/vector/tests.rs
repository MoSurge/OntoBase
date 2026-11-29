use super::*;
use crate::{attach_extensions, encode_segment};
use ontobase_id::EntityId;
use ontobase_traits::{NodeId, RoaringBitmap, TenantId};
use std::{collections::BinaryHeap, time::Instant};

struct Random(u64);
impl Random {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32) * (2.0 / (1 << 24) as f32) - 1.0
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
    let [meta, rows, codes, mut nav, raw]: [Block; 5] = blocks.try_into().unwrap();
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

fn take_best(heap: &mut BinaryHeap<(u64, u32)>, cost: f64, row: u32) {
    // Non-negative squared distances sort identically as IEEE bits and as f64.
    let pair = (cost.to_bits(), row);
    if heap.len() < 10 {
        heap.push(pair);
    } else if pair < *heap.peek().unwrap() {
        *heap.peek_mut().unwrap() = pair;
    }
}

/// Deterministic full-dimensional IID continuous corpus and independent IID
/// queries. Each shard is an actual OSEG with section-2 liveness and exact
/// f32s. Score nested predicates with a separate scalar exhaustive reference.
fn recall(n: usize, dim: usize, shards: usize, query_count: usize) {
    const DATA: u64 = 0xda54_bca1_0867_322a;
    const QUERIES: u64 = 0x37d1_8f76_17b9_84cb;
    let mut data_rng = Random(DATA);
    let mut query_rng = Random(QUERIES);
    let queries: Vec<Vec<f32>> = (0..query_count)
        .map(|_| (0..dim).map(|_| query_rng.next()).collect())
        .collect();
    let fractions = if n > 10_000 {
        vec![5, 10, 50, 250]
    } else {
        vec![5, 10, 50, 250, 500]
    };
    let runs = fractions.len() * query_count;
    let mut ground = vec![BinaryHeap::new(); runs];
    let mut proposed = vec![BinaryHeap::new(); 2 * runs];
    let mut stats = vec![(0usize, 0usize, 0usize, 0u128); 2 * fractions.len()];
    let mut routes = vec![SearchRoute::Direct; fractions.len()];
    let size = n / shards;
    println!(
        "data_seed={DATA:#x} query_seed={QUERIES:#x} uniform[-1,1) iid; rows={n} dim={dim} shards={shards} bits=4 queries={query_count} k=10"
    );
    let before = Instant::now();
    println!(
        "budgets: default={:?} low_latency={:?}",
        SearchBudget::default(),
        SearchBudget::low_latency()
    );
    for shard in 0..shards {
        let start = Instant::now();
        let raw: Vec<_> = (0..size * dim).map(|_| data_rng.next()).collect();
        let nodes: Vec<_> = (0..size)
            .map(|i| {
                (
                    NodeId::Entity(EntityId::new(0, (i + shard * size) as u64).unwrap()),
                    true,
                )
            })
            .collect();
        let graph = encode_segment(TenantId(2), &nodes, &[]).unwrap();
        let field = VectorField {
            spec: spec(dim, 4),
            rows: raw
                .chunks_exact(dim)
                .enumerate()
                .map(|(i, v)| VectorRow {
                    ordinal: LocalOrdinal(i as u32),
                    valid_start: TimestampNs(0),
                    values: v,
                })
                .collect(),
        };
        let blocks = encode_fields(size as u32, &[field]).unwrap();
        let segment = attach_extensions(&graph, blocks).unwrap();
        println!(
            "shard={shard} OSEG_bytes={} build_ms={}",
            segment.contents.len(),
            start.elapsed().as_millis()
        );
        let reader = SegmentReader::open(&segment).unwrap();
        let index = VectorIndex::open(&reader).unwrap().unwrap();
        index.validate().unwrap();
        let dense = index.fields().next().unwrap();
        let alive = reader.alive_bitmap().unwrap();
        let masks: Vec<RoaringBitmap> = fractions
            .iter()
            .map(|p| {
                alive
                    .ordinals()
                    .iter()
                    .filter(|&i| {
                        ((i as u64 * 8279 + 62347) % size as u64) < (size * p / 1000) as u64
                    })
                    .collect()
            })
            .collect();
        // Each rank is a permutation (8279 is coprime to both shard sizes).
        for (&p, mask) in fractions.iter().zip(&masks) {
            assert_eq!(mask.len() as usize, size * p / 1000);
        }
        for (qi, q) in queries.iter().enumerate() {
            for row in masks.last().unwrap() {
                let i = row as usize;
                let distance = raw[i * dim..(i + 1) * dim]
                    .iter()
                    .zip(q)
                    .map(|(&a, &b)| {
                        let diff = f64::from(a) - f64::from(b);
                        diff * diff
                    })
                    .sum::<f64>();
                for (fi, mask) in masks.iter().enumerate() {
                    if mask.contains(row) {
                        take_best(
                            &mut ground[fi * query_count + qi],
                            distance,
                            (shard * size + i) as u32,
                        );
                    }
                }
            }
            for (fi, mask) in masks.iter().enumerate() {
                for (mode, budget) in [SearchBudget::default(), SearchBudget::low_latency()]
                    .into_iter()
                    .enumerate()
                {
                    let at = Instant::now();
                    let found = dense.search(q, mask, 10, budget).unwrap();
                    let stat = &mut stats[mode * fractions.len() + fi];
                    stat.0 += found.scored;
                    stat.1 += found.links;
                    stat.2 += found.reranked;
                    stat.3 += at.elapsed().as_millis();
                    routes[fi] = found.route;
                    for (row, distance) in found.hits {
                        take_best(
                            &mut proposed[mode * runs + fi * query_count + qi],
                            distance,
                            shard as u32 * size as u32 + row,
                        );
                    }
                }
            }
        }
        println!(
            "shard={shard} complete_elapsed_ms={}",
            before.elapsed().as_millis()
        );
    }
    for (mode, name) in ["default", "low_latency"].into_iter().enumerate() {
        for (fi, p) in fractions.iter().enumerate() {
            let mut matches = 0;
            for qi in 0..query_count {
                let run = fi * query_count + qi;
                for (_, row) in &ground[run] {
                    matches +=
                        usize::from(proposed[mode * runs + run].iter().any(|(_, v)| v == row));
                }
            }
            let recall = (matches as f64) / (10 * query_count) as f64;
            let (scored, links, reranked, ms) = stats[mode * fractions.len() + fi];
            println!(
                "mode={name} sigma={}%, route={:?} recall@10={recall:.5} ({matches}/{}) scored={scored} links={links} reranked={reranked} total_query_ms={ms}",
                (*p as f64) / 10.0,
                routes[fi],
                10 * query_count
            );
            if mode == 0 {
                assert!(recall >= 0.98);
            }
        }
    }
}

#[test]
fn filtered_recall_10k_128d() {
    recall(10_000, 128, 1, 4);
}

#[test]
#[ignore = "release acceptance, ~5 GiB of vector payloads across four segments"]
fn filtered_recall_1m_1024d() {
    recall(1_000_000, 1024, 4, 16);
    #[cfg(target_os = "windows")]
    {
        let expression = format!("(Get-Process -Id {}).PeakWorkingSet64", std::process::id());
        let peak = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &expression])
            .output()
            .unwrap();
        assert!(peak.status.success());
        println!(
            "peak_working_set_bytes={}",
            String::from_utf8(peak.stdout).unwrap().trim()
        );
    }
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string("/proc/self/status")
        && let Some(peak) = status.lines().find(|line| line.starts_with("VmHWM:"))
    {
        println!("{peak}");
    }
}
