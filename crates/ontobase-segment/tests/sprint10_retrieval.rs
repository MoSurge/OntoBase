//! Release acceptance on the frozen Sprint 10 original-vector corpora.
//! The Python oracle only produces independent, untimed f64 truth files.
use ontobase_id::EntityId;
use ontobase_segment::{
    SegmentReader, attach_extensions, encode_segment,
    vector::{
        SearchBudget,
        v3::{PreparedCoarse, Slot, SlotField, SlotIndex, SlotRow, SlotSpec, encode_slots},
    },
};
use ontobase_traits::{
    media_v2::{FieldChange, FieldFormat, FieldValue, VectorMetric},
    *,
};
use std::{
    fs,
    io::{BufWriter, Write},
    path::Path,
    sync::Arc,
    time::Instant,
};

const TENANT: TenantId = TenantId(10);
const P: PredId = PredId::new(24);
const RATES: [usize; 5] = [5, 10, 50, 250, 1000];
const K: usize = 10;
const C: usize = 128;

fn words<const N: usize, T>(p: &Path, decode: impl Fn([u8; N]) -> T) -> Vec<T> {
    let b = fs::read(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let (words, tail) = b.as_chunks::<N>();
    assert!(tail.is_empty());
    words.iter().copied().map(decode).collect()
}

fn inputs(dir: &Path, stem: &str, multi: bool, dim: usize) -> (Vec<FieldValue>, Vec<usize>) {
    let offsets = words(&dir.join(format!("{stem}.idx")), u64::from_le_bytes);
    let data = words(&dir.join(format!("{stem}.f32")), f32::from_le_bytes);
    assert_eq!(offsets.first(), Some(&0));
    assert_eq!(*offsets.last().unwrap() as usize * dim, data.len());
    let mut counts = Vec::new();
    let rows = offsets
        .windows(2)
        .map(|pair| {
            let slice = &data[pair[0] as usize * dim..pair[1] as usize * dim];
            counts.push(slice.len() / dim);
            if multi {
                FieldValue::MultiVector(slice.chunks_exact(dim).map(Arc::<[f32]>::from).collect())
            } else {
                assert_eq!(slice.len(), dim);
                FieldValue::Dense(slice.into())
            }
        })
        .collect();
    (rows, counts)
}

fn node(row: usize) -> NodeId {
    NodeId::Entity(EntityId::new(TENANT.0, (row + 1) as u64).unwrap())
}

fn change(i: usize, value: FieldValue, format: FieldFormat) -> FieldChange {
    FieldChange {
        model_id: 1,
        format,
        value: Some(value),
        fact: FactRecord {
            handle: FactHandle {
                tenant: TENANT,
                id: FactId::new(TENANT.0, (i + 1) as u64).unwrap(),
                kind: FactKind::Stated,
                trust: TrustTier::ExternalUntrusted,
                namespace: "public".into(),
                policy_tags: Arc::default(),
            },
            subject: node(i),
            predicate: P,
            object: EncodedValue::node(node(i)),
            valid: ValidInterval::new(TimestampNs(0), None).unwrap(),
            confidence: Confidence::from_bits(0x3c00).unwrap(),
            props_ref: None,
        },
    }
}

fn ordered(pair: &mut [(u32, f64)]) {
    pair.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
}

fn row_list(hits: &[(u32, f64)]) -> String {
    hits.iter()
        .map(|hit| hit.0.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

fn overlap(hits: &[(u32, f64)], truth: &[(u32, f64)]) -> usize {
    truth
        .iter()
        .filter(|(r, _)| hits.iter().any(|(h, _)| r == h))
        .count()
}

// Exhaustive candidate-space ceilings, measured only on the 32 calibration
// queries. No held-out labels or timings enter this diagnostic.
fn diagnose(
    field: &Slot,
    original_fdes: &[Vec<f32>],
    queries: &[FieldValue],
    masks: &[u32],
    truth: &[f64],
    out: &Path,
) {
    let n = original_fdes.len();
    let mut log = BufWriter::new(fs::File::create(out.join("candidate-ceilings.tsv")).unwrap());
    writeln!(
        log,
        "query\trate_pm\tnavigation_matches\tquantized_matches\tunquantized_matches"
    )
    .unwrap();
    let budget = SearchBudget {
        max_scores: 8192,
        max_links: 65_536,
        max_rerank: C,
    };
    for q in 0..32 {
        let prepared = PreparedCoarse::new(&field.spec, &queries[q]).unwrap();
        let q_fde = field.spec.coarse(&queries[q], true).unwrap();
        let quantized: Vec<f64> = (0..n)
            .map(|i| prepared.estimate(field, i as u32).unwrap())
            .collect();
        let unquantized: Vec<f64> = original_fdes
            .iter()
            .map(|d| {
                let mut lane = [0.0_f64; 8];
                for (q, d) in q_fde.as_chunks::<8>().0.iter().zip(d.as_chunks::<8>().0) {
                    for j in 0..8 {
                        lane[j] += f64::from(q[j]) * f64::from(d[j]);
                    }
                }
                lane.into_iter().sum()
            })
            .collect();
        for rate in RATES {
            let mask: RoaringBitmap = masks[q * n..q * n + n * rate / 1000]
                .iter()
                .copied()
                .collect();
            let top = |scores: &[f64], k: usize| {
                let mut r: Vec<_> = mask.iter().map(|i| (i, scores[i as usize])).collect();
                ordered(&mut r);
                r.truncate(k);
                r
            };
            let expected = top(&truth[q * n..(q + 1) * n], 10);
            let nav = field
                .candidates(&queries[q], &mask, C.min(mask.len() as usize), budget)
                .unwrap();
            writeln!(
                log,
                "{q}\t{rate}\t{}\t{}\t{}",
                overlap(&nav.hits, &expected),
                overlap(&top(&quantized, C), &expected),
                overlap(&top(&unquantized, C), &expected)
            )
            .unwrap();
        }
    }
}

#[test]
#[ignore = "release acceptance; generated frozen corpus, original f32 and independent f64 oracle"]
fn multimodal_filtered_retrieval() {
    let dir = std::env::var_os("ONTOBASE_S10_DATA")
        .expect("set ONTOBASE_S10_DATA to real or synthetic corpus");
    let dir = Path::new(&dir);
    let model = std::env::var("ONTOBASE_S10_MODEL").expect("multi, 256, 512, or 768");
    let multi = model == "multi";
    let ci = std::env::var_os("ONTOBASE_S10_CI").is_some();
    let dims = if ci {
        32
    } else if multi {
        128
    } else {
        768
    };
    let prefix = if multi { "multi" } else { "mrl" };
    let (docs, lengths) = inputs(dir, &format!("{prefix}-doc"), multi, dims);
    let (queries, qlens) = inputs(dir, &format!("{prefix}-query"), multi, dims);
    let n = docs.len();
    let masks = words(&dir.join("masks.u32"), u32::from_le_bytes);
    let truth = words(&dir.join(format!("{prefix}-truth.f64")), f64::from_le_bytes);
    assert_eq!(masks.len(), n * queries.len());
    assert_eq!(truth.len(), masks.len());
    let format = if multi {
        FieldFormat::MultiVector {
            token_dim: dims as u32,
            metric: VectorMetric::InnerProduct,
        }
    } else {
        let p = model.parse::<u32>().unwrap();
        assert!([256, 512, 768].contains(&p));
        FieldFormat::Matryoshka {
            dim: 768,
            prefix_dim: p,
            bit_width: 4,
            metric: VectorMetric::Cosine,
        }
    };
    let t = Instant::now();
    let graph = encode_segment(
        TENANT,
        &(0..n).map(|i| (node(i), true)).collect::<Vec<_>>(),
        &[],
    )
    .unwrap();
    let rows: Vec<_> = docs
        .into_iter()
        .enumerate()
        .map(|(i, v)| change(i, v, format))
        .collect();
    let spec = SlotSpec::new(P, 1, format, None).unwrap();
    let diagnose_candidates = multi && std::env::var_os("ONTOBASE_S10_DIAGNOSE").is_some();
    let fdes: Vec<_> = if diagnose_candidates {
        rows.iter()
            .map(|r| spec.coarse(r.value.as_ref().unwrap(), false).unwrap())
            .collect()
    } else {
        Vec::new()
    };
    let fields = [SlotField {
        spec: &spec,
        rows: rows
            .iter()
            .enumerate()
            .map(|(i, change)| SlotRow {
                ordinal: LocalOrdinal(i as u32),
                change,
            })
            .collect(),
    }];
    let blocks = encode_slots(TENANT, n as u32, &fields).unwrap();
    drop(rows);
    let section_sizes = blocks
        .iter()
        .map(|b| (b.kind, b.bytes.len()))
        .collect::<Vec<_>>();
    let segment = attach_extensions(&graph, blocks).unwrap();
    let reader = SegmentReader::open(&segment).unwrap();
    let index = SlotIndex::open(&reader).unwrap().unwrap();
    let field = index.field(P, 1, format.modality()).unwrap();
    // Bind the public namespace, model and business instant to the opened
    // immutable snapshot once. Timed searches intersect its entitlement bitmap
    // with exactly the same per-query business filter in both paths.
    let granted: RoaringBitmap = (0..field.rows() as u32)
        .filter(|&i| {
            let witness = field.witness(i).unwrap();
            let fact = &witness.fact;
            reader.is_alive(field.identity(i).unwrap().0).unwrap()
                && fact.handle.tenant == TENANT
                && fact.handle.kind == FactKind::Stated
                && fact.handle.namespace.as_ref() == "public"
                && fact.handle.policy_tags.is_empty()
                && fact.valid.contains(TimestampNs(0))
                && witness.model_id == 1
                && fact.predicate == P
        })
        .collect();
    assert_eq!(granted.len(), n as u64);
    if diagnose_candidates {
        diagnose(field, &fdes, &queries, &masks, &truth, dir);
        return;
    }
    println!(
        "model={model} docs={n} build_s={:.3} coarse_bytes={} raw_bytes={} oseg_bytes={} sections={section_sizes:?}",
        t.elapsed().as_secs_f64(),
        field.coarse_bytes(),
        field.raw_bytes(),
        segment.contents.len()
    );
    let budget = SearchBudget {
        max_scores: 8192,
        max_links: 65_536,
        max_rerank: C,
    };
    let calibration = std::env::var_os("ONTOBASE_S10_CALIBRATE").is_some();
    let (first, end, rounds) = if calibration {
        (0, 32, 1)
    } else if ci {
        (32, 48, 1)
    } else {
        (32, 160, 5)
    };
    let run = if calibration {
        "calibration"
    } else {
        "release"
    };
    let mut log = BufWriter::new(fs::File::create(dir.join(format!("{model}-{run}.tsv"))).unwrap());
    writeln!(log,"model\trate_pm\tq\tround\tvisible\tmatches\tcoarse10\tcoarse128\tann_us\texact_us\tscored\tlinks\treranked\tann_token_dots\tann_raw_bytes\tbrute_token_dots\troute\thits\tordered_hits\toracle_top10\tcoarse_ids\texact_top10\texact_order_ok\tmax_score_error_ratio").unwrap();
    for rate in RATES {
        let size = n * rate / 1000;
        for round in 0..rounds {
            // Warmups are outside timing and outside the blind-query range.
            let warmups = if round == 0 { 16 } else { 0 };
            for seq in 0..warmups + end - first {
                let warm = seq < warmups;
                let qi = if warm { seq } else { first + seq - warmups };
                let filter = &masks[qi * n..qi * n + size];
                let make_mask = || &granted & filter.iter().copied().collect::<RoaringBitmap>();
                let q = &queries[qi];
                let ann = || {
                    let start = Instant::now();
                    let res = field
                        .search_with_candidates(q, &make_mask(), K, budget)
                        .unwrap();
                    (res, start.elapsed().as_micros())
                };
                let brute = || {
                    let start = Instant::now();
                    let prepared = field.prepare(q).unwrap();
                    let mut scores: Vec<_> = make_mask()
                        .iter()
                        .map(|i| (i, field.exact_prepared(i, &prepared).unwrap()))
                        .collect();
                    // The optimized reference only selects/sorts the ten requested results.
                    if scores.len() > K {
                        scores.select_nth_unstable_by(K, |a, b| {
                            b.1.total_cmp(&a.1).then(a.0.cmp(&b.0))
                        });
                        scores.truncate(K);
                    }
                    ordered(&mut scores);
                    (scores, start.elapsed().as_micros())
                };
                let (((res, shortlist), at), (exact, et)) = if (qi + round) % 2 == 0 {
                    (ann(), brute())
                } else {
                    let e = brute();
                    (ann(), e)
                };
                if warm {
                    continue;
                }
                let mut reference: Vec<_> = filter
                    .iter()
                    .map(|&i| (i, truth[qi * n + i as usize]))
                    .collect();
                ordered(&mut reference);
                reference.truncate(K);
                let exact_order_ok = exact
                    .iter()
                    .map(|row| row.0)
                    .eq(reference.iter().map(|row| row.0));
                // Independently verify every reranked original once per held-out
                // query and filter. Keep verification outside the two timers.
                let prepared = field.prepare(q).unwrap();
                let shortlist_scores = shortlist
                    .iter()
                    .take(if round == 0 { C } else { 0 })
                    .map(|&(row, _)| (row, field.exact_prepared(row, &prepared).unwrap()));
                let max_score_error_ratio = res
                    .hits
                    .iter()
                    .chain(&exact)
                    .copied()
                    .chain(shortlist_scores)
                    .map(|(row, score)| {
                        let expected = truth[qi * n + row as usize];
                        assert!(score.is_finite() && expected.is_finite());
                        (score - expected).abs() / expected.abs().max(1.0)
                    })
                    .fold(0.0, f64::max);
                let direct_coarse;
                let coarse = if size <= C {
                    direct_coarse = field
                        .candidates(q, &make_mask(), C.min(size), budget)
                        .unwrap();
                    &direct_coarse.hits
                } else {
                    &shortlist
                };
                let coarse10 = overlap(&coarse[..coarse.len().min(K)], &reference);
                let c128 = overlap(&coarse[..], &reference);
                assert_eq!(res.reranked, shortlist.len());
                let read_tokens: usize =
                    shortlist.iter().map(|&(id, _)| lengths[id as usize]).sum();
                let all_tokens: usize = filter.iter().map(|&id| lengths[id as usize]).sum();
                writeln!(log,"{model}\t{rate}\t{qi}\t{round}\t{size}\t{}\t{coarse10}\t{c128}\t{at}\t{et}\t{}\t{}\t{}\t{}\t{}\t{}\t{:?}\t{}\t{}\t{}\t{}\t{}\t{}\t{max_score_error_ratio:e}",
                         overlap(&res.hits,&reference),res.scored,res.links,res.reranked,
                         read_tokens*qlens[qi],read_tokens*dims*4,all_tokens*qlens[qi],res.route,res.hits.len(),row_list(&res.hits),row_list(&reference),row_list(coarse), row_list(&exact), u8::from(exact_order_ok)).unwrap();
                assert!(
                    res.scored <= budget.max_scores
                        && res.links <= budget.max_links
                        && res.reranked <= C
                );
            }
            log.flush().unwrap();
            println!("model={model} rate_pm={rate} round={round} source={run}");
        }
    }
}
