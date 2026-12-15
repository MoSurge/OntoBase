//! Release-only ADR-024 acceptance over read-only SQuAD 10K originals.
//! The separate generator produces the unused dev questions in a scratch directory.
#![forbid(unsafe_code)]
use ontobase_id::EntityId;
use ontobase_segment::{
    SegmentReader, attach_extensions, encode_segment,
    vector::{
        SearchBudget, SearchResult,
        v3::{DenseSearchOptions, Slot, SlotField, SlotIndex, SlotRow, SlotSpec, encode_slots},
    },
};
use ontobase_traits::{
    media_v2::{FieldChange, FieldFormat, FieldValue, VectorMetric},
    *,
};
use std::{env, fs, path::Path, sync::Arc, time::Instant};

const N: usize = 10_000;
const K: usize = 10;
const D: usize = 768;
const TENANT: TenantId = TenantId(10);

fn node(i: usize) -> NodeId {
    NodeId::Entity(EntityId::new(TENANT.0, i as u64 + 1).unwrap())
}

fn read(path: &Path, count: usize, l2: bool) -> Vec<Arc<[f32]>> {
    let bytes = fs::read(path).unwrap();
    assert_eq!(bytes.len(), count * D * 4);
    bytes
        .as_chunks::<{ D * 4 }>()
        .0
        .iter()
        .map(|row| {
            let mut v: Vec<f32> = row
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(f32::from_le_bytes)
                .collect();
            let norm = v.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>().sqrt();
            assert!(norm > 0. && norm.is_finite());
            if l2 {
                for x in &mut v {
                    *x = (f64::from(*x) / norm) as f32;
                }
            }
            v.into()
        })
        .collect()
}

fn build(docs: &[Arc<[f32]>], l2: bool) -> SlotIndex {
    let predicate = PredId::new(if l2 { 43 } else { 24 });
    let format = if l2 {
        FieldFormat::Dense {
            dim: 768,
            bit_width: 5,
            metric: VectorMetric::SquaredL2,
        }
    } else {
        FieldFormat::Matryoshka {
            dim: 768,
            prefix_dim: 768,
            bit_width: 4,
            metric: VectorMetric::Cosine,
        }
    };
    let spec = SlotSpec::new(predicate, 1, format, None).unwrap();
    let rows: Vec<_> = docs
        .iter()
        .enumerate()
        .map(|(i, v)| FieldChange {
            model_id: 1,
            format,
            value: Some(FieldValue::Dense(v.clone())),
            fact: FactRecord {
                handle: FactHandle {
                    tenant: TENANT,
                    id: FactId::new(TENANT.0, i as u64 + 1).unwrap(),
                    kind: FactKind::Stated,
                    trust: TrustTier::ExternalUntrusted,
                    namespace: "public".into(),
                    policy_tags: Arc::default(),
                },
                subject: node(i),
                predicate,
                object: EncodedValue::node(node(i)),
                valid: ValidInterval::new(TimestampNs(0), None).unwrap(),
                confidence: Confidence::from_bits(0x3c00).unwrap(),
                props_ref: None,
            },
        })
        .collect();
    let slot = SlotField {
        spec: &spec,
        rows: rows
            .iter()
            .enumerate()
            .map(|(i, change)| SlotRow {
                ordinal: LocalOrdinal(i as u32),
                change,
            })
            .collect(),
    };
    let graph = encode_segment(
        TENANT,
        &(0..N).map(|i| (node(i), true)).collect::<Vec<_>>(),
        &[],
    )
    .unwrap();
    let bytes =
        attach_extensions(&graph, encode_slots(TENANT, N as u32, &[slot]).unwrap()).unwrap();
    let reader = SegmentReader::open(&bytes).unwrap();
    SlotIndex::open(&reader).unwrap().unwrap()
}

// Independent scalar f64 ground truth. This is outside every timed interval.
fn oracle(docs: &[Arc<[f32]>], q: &[f32], l2: bool) -> Vec<u32> {
    let mut costs: Vec<_> = docs
        .iter()
        .enumerate()
        .map(|(row, v)| {
            let mut acc = 0.;
            let mut norm = 0.;
            for (&x, &y) in q.iter().zip(v.iter()) {
                let (x, y) = (f64::from(x), f64::from(y));
                if l2 {
                    acc += (x - y) * (x - y);
                } else {
                    acc -= x * y;
                    norm += y * y;
                }
            }
            // The positive query norm is common across all rows.
            (row as u32, if l2 { acc } else { acc / norm.sqrt() })
        })
        .collect();
    costs.sort_unstable_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
    costs.iter().take(K).map(|p| p.0).collect()
}

fn run(slot: &Slot, mask: &RoaringBitmap, query: &FieldValue, cap: usize) -> SearchResult {
    if cap == 0 {
        return slot
            .search(query, mask, K, SearchBudget::default())
            .unwrap();
    }
    let budget = SearchBudget {
        max_scores: N,
        max_rerank: cap,
        max_links: 0,
    };
    let mode = if cap == N {
        DenseSearchOptions::Exact(budget)
    } else {
        DenseSearchOptions::HighRecall(budget)
    };
    slot.search_with_options(query, mask, K, mode).unwrap()
}

#[test]
#[ignore = "release acceptance, frozen SQuAD and disjoint dev query population"]
fn full_visibility_ann() {
    let real = env::var_os("S16_REAL").unwrap();
    let root = Path::new(&real);
    let split = env::var("S16_SPLIT").unwrap();
    let caps = if split == "calibrate" {
        vec![32, 64, 128]
    } else {
        let cap: usize = env::var("S16_CAP").unwrap().parse().unwrap();
        assert!([32, 64, 128].contains(&cap));
        vec![0, cap, N]
    };
    let mask: RoaringBitmap = (0..N as u32).collect();
    for l2 in [true, false] {
        let panel = if l2 { "C1" } else { "B3" };
        let docs = read(&root.join("mrl-doc.f32"), N, l2);
        let mut q = read(&root.join("mrl-query.f32"), 160, l2);
        let index = build(&docs, l2);
        let slot = index.fields().next().unwrap();
        let (offset, n) = match split.as_str() {
            "calibrate" => (0, 32),
            "regression" => (32, 128),
            "blind" => {
                q.extend(read(Path::new(&env::var_os("S16_BLIND").unwrap()), 128, l2));
                (160, 128)
            }
            _ => panic!("unknown split"),
        };
        for input in q.iter().take(20) {
            for &cap in &caps {
                let probe = run(slot, &mask, &FieldValue::Dense(input.clone()), cap);
                assert_eq!(probe.hits.len(), K);
            }
        }
        for (i, input) in q.iter().enumerate().skip(offset).take(n) {
            let truth = oracle(&docs, input, l2);
            let value = FieldValue::Dense(input.clone());
            for j in 0..caps.len() {
                let cap = caps[(i + j) % caps.len()];
                let started = Instant::now();
                let res = run(slot, &mask, &value, cap);
                let ns = started.elapsed().as_nanos();
                let ids: Vec<_> = res.hits.iter().map(|h| h.0).collect();
                if cap > 0 {
                    assert_eq!((res.scored, res.reranked, res.links), (N, cap, 0));
                }
                if cap == N {
                    assert_eq!(ids, truth);
                }
                let hits = ids.iter().filter(|id| truth.contains(id)).count();
                println!(
                    "sample {panel} {i} {cap} {ns} {hits} {} {} {} {} {truth:?} {ids:?}",
                    res.scored, res.reranked, res.routing_scores, res.links
                );
            }
        }
    }
}
