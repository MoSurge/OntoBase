use super::*;
use std::{
    collections::BinaryHeap,
    hint::black_box,
    time::{Duration, Instant},
};

const GEOMETRY: u64 = 0x1357_9bdf_fdb9_7531;
const DATA: u64 = 0xda54_bca1_0867_322a;
const QUERIES: u64 = 0x37d1_8f76_17b9_84cb;
const FILTER: u64 = 0x7f4a_7c15_ab91_c507;
const TOPICS: usize = 64;
const RANK: usize = 6;
const K: usize = 10;

/// Mixture of low-rank affine subspaces with a full-dimensional residual.
/// Only sampled f32 vectors cross the boundary into production index code.
struct Corpus {
    dim: usize,
    geometry: Vec<f32>,
}

impl Corpus {
    fn new(dim: usize, seed: u64) -> Self {
        let mut rng = Random(seed);
        let geometry = (0..TOPICS * (RANK + 1) * dim).map(|_| rng.next()).collect();
        Self { dim, geometry }
    }

    fn sample(&self, rng: &mut Random, out: &mut [f32]) {
        let topic = (rng.bits() >> 58) as usize;
        let stride = (RANK + 1) * self.dim;
        let (center, basis) =
            self.geometry[topic * stride..(topic + 1) * stride].split_at(self.dim);
        out.copy_from_slice(center);
        for axis in basis.chunks_exact(self.dim) {
            // Sum of six U[-1,1) variates has variance two.
            let z: f32 = (0..6).map(|_| rng.next()).sum::<f32>() * std::f32::consts::FRAC_1_SQRT_2;
            let weight = z * 0.65 / (RANK as f32).sqrt();
            for (v, &direction) in out.iter_mut().zip(axis) {
                *v += weight * direction;
            }
        }
        for v in out {
            *v += 0.08 * rng.next();
        }
    }
}

type Top = BinaryHeap<(u64, u32)>;

fn take_best(heap: &mut Top, cost: f64, row: u32) {
    // IEEE bit order matches numeric order for finite non-negative distances.
    let pair = (cost.to_bits(), row);
    if heap.len() < K {
        heap.push(pair);
    } else if pair < *heap.peek().unwrap() {
        *heap.peek_mut().unwrap() = pair;
    }
}

fn ordered_ids(heap: &Top) -> Vec<u32> {
    heap.clone()
        .into_sorted_vec()
        .into_iter()
        .map(|(_, row)| row)
        .collect()
}

fn masks(alive: &RoaringBitmap, n: usize, rates: &[usize], rng: &mut Random) -> Vec<RoaringBitmap> {
    let mut permutation: Vec<_> = (0..n as u32).collect();
    for i in (1..n).rev() {
        // Multiply-high range reduction for the bounded Fisher–Yates draw.
        let other = ((u128::from(rng.bits()) * (i + 1) as u128) >> 64) as usize;
        permutation.swap(i, other);
    }
    rates
        .iter()
        .map(|&p| {
            let count = n * p / 1000;
            let filter: RoaringBitmap = permutation[..count].iter().copied().collect();
            let result = alive & filter;
            assert_eq!(result.len() as usize, count);
            result
        })
        .collect()
}

/// Compute the oracle on original host-native f32 coordinates, independently
/// of OSEG decoding, quantization, navigation and the production distance kernel.
fn oracle(raw: &[f32], q: &[f32], mask: &RoaringBitmap) -> Top {
    let mut result = Top::new();
    for row in mask {
        let start = row as usize * q.len();
        let cost = raw[start..start + q.len()]
            .iter()
            .zip(q)
            .map(|(&x, &y)| {
                let d = f64::from(x) - f64::from(y);
                d * d
            })
            .sum();
        take_best(&mut result, cost, row);
    }
    result
}

/// Timed, optimized exhaustive comparator over the very same OSEG, mask, raw
/// payload and exact reranking kernel as the ANN route. No decoding allocation.
fn exact_scan(dense: &DenseField, q: &[f32], mask: &RoaringBitmap) -> Top {
    let mut result = Top::new();
    for row in mask {
        take_best(
            &mut result,
            kernels::l2(dense.raw_row(row).unwrap(), q),
            row,
        );
    }
    result
}

fn assert_graph_discovers_neighbor(
    dense: &DenseField,
    raw: &[f32],
    q: &[f32],
    mask: &RoaringBitmap,
) {
    let budget = SearchBudget::default();
    let mut rotated = Vec::new();
    quant::Rotation::new(q.len(), dense.spec.seed()).apply(q, &mut rotated);
    let starters = dense
        .routed_starters(&rotated, mask, budget.default_ef(K), 16, budget)
        .unwrap();
    // Enough filtered entries to skip the fallback starters. Exclude the
    // possible four rank-based restarts as well when crediting a graph hop.
    assert!(starters.rows.len() >= K);
    let mut initial: RoaringBitmap = starters.rows.into_iter().collect();
    for i in 0..4 {
        initial.insert(mask.select((mask.len() * (2 * i + 1) / 8) as u32).unwrap());
    }
    let truth = ordered_ids(&oracle(raw, q, mask));
    let result = dense.search(q, mask, K, budget).unwrap();
    assert_eq!(result.route, SearchRoute::Acorn1);
    assert!(
        result
            .hits
            .iter()
            .any(|(row, _)| truth.contains(row) && !initial.contains(*row))
    );
}

#[derive(Default, Clone)]
struct QueryRun {
    truth: Top,
    actual: Top,
    exact: Top,
    ann_time: Duration,
    scan_time: Duration,
    visible: usize,
    scored: usize,
    routing_scores: usize,
    reranked: usize,
    links: usize,
}

impl QueryRun {
    fn compare(
        &mut self,
        dense: &DenseField,
        q: &[f32],
        mask: &RoaringBitmap,
        offset: u32,
        route: SearchRoute,
    ) {
        let start = Instant::now();
        let found = dense.search(q, mask, K, SearchBudget::default()).unwrap();
        for &(row, distance) in &found.hits {
            take_best(&mut self.actual, distance, row + offset);
        }
        self.ann_time += start.elapsed();
        assert_eq!(found.route, route);
        assert!(found.hits.iter().all(|(row, _)| mask.contains(*row)));
        self.visible += mask.len() as usize;
        self.scored += found.scored;
        self.routing_scores += found.routing_scores;
        self.reranked += found.reranked;
        self.links += found.links;
    }

    fn scan(&mut self, dense: &DenseField, q: &[f32], mask: &RoaringBitmap, offset: u32) {
        let start = Instant::now();
        for (bits, row) in exact_scan(dense, q, mask) {
            take_best(&mut self.exact, f64::from_bits(bits), row + offset);
        }
        self.scan_time += start.elapsed();
    }
}

fn latency(times: impl Iterator<Item = Duration>) -> (f64, f64) {
    let mut ms: Vec<_> = times.map(|t| 1000. * t.as_secs_f64()).collect();
    ms.sort_unstable_by(f64::total_cmp);
    (
        ms.iter().sum::<f64>() / ms.len() as f64,
        ms[(95 * ms.len()).div_ceil(100) - 1],
    )
}

fn expected_route(shard_size: usize, per_mille: usize) -> SearchRoute {
    match (shard_size, per_mille) {
        (_, 5) | (10_000, 10 | 50) => SearchRoute::Direct,
        (10_000, 500) => SearchRoute::MaskedWalk,
        (_, 10 | 50 | 250) => SearchRoute::Acorn1,
        _ => panic!("unrecognized benchmark size or filter rate"),
    }
}

fn check_results(runs: &[Vec<QueryRun>], rates: &[usize], size: usize, acceptance: bool) {
    let mut failures = Vec::new();
    for (&p, by_query) in rates.iter().zip(runs) {
        let mut matches = 0;
        for (query, run) in by_query.iter().enumerate() {
            let ids = ordered_ids(&run.truth);
            assert_eq!(
                ordered_ids(&run.exact),
                ids,
                "SIMD reference disagrees with independent scalar oracle"
            );
            let actual = ordered_ids(&run.actual);
            matches += ids.iter().filter(|row| actual.contains(row)).count();
            if std::env::var_os("ONTOBASE_BENCH_SEED").is_some() {
                println!(
                    "vector_case sigma_per_mille={p} query={query} truth={ids:?} actual={actual:?} scored={} visible={} ann_ns={} scan_ns={}",
                    run.scored,
                    run.visible,
                    run.ann_time.as_nanos(),
                    run.scan_time.as_nanos()
                );
            }
        }
        let possible = K * by_query.len();
        let recall = matches as f64 / possible as f64;
        let scored = by_query.iter().map(|r| r.scored).sum::<usize>();
        let visible = by_query.iter().map(|r| r.visible).sum::<usize>();
        let ratio = scored as f64 / visible as f64;
        let (mean, p95) = latency(by_query.iter().map(|r| r.ann_time));
        let (scan_mean, scan_p95) = latency(by_query.iter().map(|r| r.scan_time));
        let route = expected_route(size, p);
        let speedup = scan_mean / mean;
        println!(
            "sigma={:.1}% route={route:?} recall@10={recall:.5} ({matches}/{possible}) scored={scored} visible={visible} scored/visible={ratio:.5} routing_scores={} links={} reranked={} ann_mean_ms/query={mean:.3} ann_p95_ms/query={p95:.3} simd_scan_mean_ms/query={scan_mean:.3} simd_scan_p95_ms/query={scan_p95:.3} speedup={speedup:.2}x",
            p as f64 / 10.,
            by_query.iter().map(|r| r.routing_scores).sum::<usize>(),
            by_query.iter().map(|r| r.links).sum::<usize>(),
            by_query.iter().map(|r| r.reranked).sum::<usize>()
        );
        if recall < 0.98 {
            failures.push(format!("sigma={p}/1000 recall {recall:.5} < 0.98"));
            for (query, run) in by_query.iter().enumerate() {
                let actual = ordered_ids(&run.actual);
                let missing: Vec<_> = ordered_ids(&run.truth)
                    .into_iter()
                    .filter(|row| !actual.contains(row))
                    .collect();
                if !missing.is_empty() {
                    println!(
                        "sigma={p}/1000 query={query} missing_rows={missing:?} scored={} routing_scores={} links={}",
                        run.scored, run.routing_scores, run.links
                    );
                }
            }
        }
        if acceptance && [50, 250].contains(&p) && (route != SearchRoute::Acorn1 || ratio >= 0.15) {
            failures.push(format!(
                "sigma={p}/1000 requires Acorn1 and scored/visible < 0.15"
            ));
        }
        if acceptance && [10, 50, 250].contains(&p) && speedup < 1.25 {
            failures.push(format!("sigma={p}/1000 speedup {speedup:.2}x < 1.25x"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("; "));
}

fn recall(size: usize, dim: usize, shards: usize, query_count: usize) {
    let acceptance = size >= 250_000;
    let rates: &[usize] = if acceptance {
        &[5, 10, 50, 250]
    } else {
        &[5, 10, 50, 250, 500]
    };
    let seed = std::env::var("ONTOBASE_BENCH_SEED")
        .ok()
        .map(|s| s.parse::<u64>().unwrap())
        .unwrap_or(0);
    let (geometry, data, query, mask) =
        (GEOMETRY ^ seed, DATA ^ seed, QUERIES ^ seed, FILTER ^ seed);
    let corpus = Corpus::new(dim, geometry);
    let mut data_rng = Random(data);
    let mut query_rng = Random(query);
    let mut mask_rng = Random(mask);
    let queries: Vec<_> = (0..query_count + 1)
        .map(|_| {
            let mut v = vec![0.; dim];
            corpus.sample(&mut query_rng, &mut v);
            v
        })
        .collect();
    let (warm_query, queries) = queries.split_last().unwrap();
    let mut runs = vec![vec![QueryRun::default(); query_count]; rates.len()];
    println!(
        "data_seed={data:#x} query_seed={query:#x} geometry_seed={geometry:#x} mask_seed={mask:#x} rows={} dim={dim} shards={shards} bits=4 queries={query_count} k={K}",
        size * shards
    );
    println!(
        "64 equiprobable topics; topic-specific rank=6 affine subspace; center,basis=U[-1,1); z=sum(6*U[-1,1))/sqrt(2); x=center+0.65/sqrt(6)*basis*z+0.08*U[-1,1) independent residual; no normalization"
    );
    println!(
        "mask=independent seeded shuffle per shard, exact nested cardinalities; default budget={:?}",
        SearchBudget::default()
    );
    println!(
        "scored=visible row evaluations + routing prototype evaluations; reranked=additional full-precision reads of previously scored candidates; visible=sum of filtered row counts over queries and shards"
    );
    #[cfg(target_arch = "x86_64")]
    let avx2 = std::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let avx2 = false;
    println!(
        "exact_kernel_backend={}",
        if avx2 { "AVX2" } else { "scalar" }
    );
    println!(
        "one independent warmup query per shard and rate; alternate ANN/SIMD order; per-query latency=sum timed serial shard searches including global top-k merge; P95=nearest rank; decoded top-k compared to independent native-f32 exhaustive oracle"
    );
    let before = Instant::now();
    for shard in 0..shards {
        let offset = (shard * size) as u32;
        let mut raw = vec![0.; size * dim];
        for row in raw.chunks_exact_mut(dim) {
            corpus.sample(&mut data_rng, row);
        }
        let nodes = (0..size)
            .map(|row| {
                (
                    NodeId::Entity(EntityId::new(0, u64::from(offset) + row as u64).unwrap()),
                    true,
                )
            })
            .collect::<Vec<_>>();
        let start = Instant::now();
        let graph = encode_segment(TenantId(2), &nodes, &[]).unwrap();
        let rows = raw
            .chunks_exact(dim)
            .enumerate()
            .map(|(row, values)| VectorRow {
                ordinal: LocalOrdinal(row as u32),
                valid_start: TimestampNs(0),
                values,
            })
            .collect();
        let blocks = encode_fields(
            size as u32,
            &[VectorField {
                spec: spec(dim, 4),
                rows,
            }],
        )
        .unwrap();
        let segment = attach_extensions(&graph, blocks).unwrap();
        println!(
            "shard={shard} oseg_bytes={} build_ms={}",
            segment.contents.len(),
            start.elapsed().as_millis()
        );
        let reader = SegmentReader::open(&segment).unwrap();
        let index = VectorIndex::open(&reader).unwrap().unwrap();
        index.validate().unwrap();
        let dense = index.fields().next().unwrap();
        let alive = reader.alive_bitmap().unwrap();
        let filters = masks(alive.ordinals(), size, rates, &mut mask_rng);
        for (&p, mask) in rates.iter().zip(&filters) {
            black_box(
                dense
                    .search(warm_query, mask, K, SearchBudget::default())
                    .unwrap(),
            );
            black_box(exact_scan(dense, warm_query, mask));
            if !acceptance && p == 250 {
                assert_graph_discovers_neighbor(dense, &raw, warm_query, mask);
            }
        }
        for (qi, q) in queries.iter().enumerate() {
            for (fi, mask) in filters.iter().enumerate() {
                let run = &mut runs[fi][qi];
                let route = expected_route(size, rates[fi]);
                if (qi + fi + shard).is_multiple_of(2) {
                    run.compare(dense, q, mask, offset, route);
                    run.scan(dense, q, mask, offset);
                } else {
                    run.scan(dense, q, mask, offset);
                    run.compare(dense, q, mask, offset, route);
                }
                for (bits, row) in oracle(&raw, q, mask) {
                    take_best(&mut run.truth, f64::from_bits(bits), row + offset);
                }
            }
        }
        println!(
            "shard={shard} total_elapsed_ms={}",
            before.elapsed().as_millis()
        );
    }
    check_results(&runs, rates, size, acceptance);
}

#[test]
fn filtered_recall_10k_128d() {
    recall(10_000, 128, 1, 4);
}

#[test]
fn uniform_unclustered_vectors_obey_sparse_masks_and_search_budgets() {
    let n = 10_000;
    let dim = 32;
    let mut rng = Random(DATA);
    let raw = (0..n * dim).map(|_| rng.next()).collect::<Vec<_>>();
    let rows = raw
        .chunks_exact(dim)
        .enumerate()
        .map(|(i, values)| VectorRow {
            ordinal: LocalOrdinal(i as u32),
            valid_start: TimestampNs(0),
            values,
        })
        .collect();
    let blocks = encode_fields(
        n as u32,
        &[VectorField {
            spec: spec(dim, 4),
            rows,
        }],
    )
    .unwrap();
    let [meta, rows, codes, nav, raw_block] = blocks.try_into().unwrap();
    let idx = VectorIndex::decode(n as u32, meta, [rows, codes, nav, raw_block]).unwrap();
    idx.validate().unwrap();
    let dense = idx.fields().next().unwrap();
    let mut queries = Random(QUERIES);
    let q = (0..dim).map(|_| queries.next()).collect::<Vec<_>>();
    let alive = (0..n as u32).collect();
    let filters = masks(&alive, n, &[5, 500], &mut Random(FILTER));
    let direct = dense
        .search(&q, &filters[0], K, SearchBudget::default())
        .unwrap();
    assert_eq!(direct.route, SearchRoute::Direct);
    assert_eq!(
        direct.hits.iter().map(|h| h.0).collect::<Vec<_>>(),
        ordered_ids(&oracle(&raw, &q, &filters[0]))
    );
    let budget = SearchBudget {
        max_scores: 512,
        max_links: 4096,
        max_rerank: 32,
    };
    let walk = dense.search(&q, &filters[1], K, budget).unwrap();
    assert_eq!(walk.route, SearchRoute::MaskedWalk);
    assert_eq!(walk.hits.len(), K);
    assert!(
        walk.scored <= budget.max_scores
            && walk.links <= budget.max_links
            && walk.reranked <= budget.max_rerank
    );
    for (row, distance) in walk.hits {
        assert!(filters[1].contains(row));
        let begin = row as usize * dim;
        assert_eq!(distance, squared_l2(&raw[begin..begin + dim], &q).unwrap());
    }
}

#[test]
#[ignore = "development check on one 250k OSEG using release acceptance thresholds"]
fn filtered_recall_250k_1024d() {
    recall(250_000, 1024, 1, 16);
}

#[test]
#[ignore = "release acceptance, four physical OSEG shards and one million vectors"]
fn filtered_recall_1m_1024d() {
    recall(250_000, 1024, 4, 16);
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
