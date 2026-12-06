//! Release acceptance on the frozen Sprint 10 original-vector corpora.
//! The Python oracle only produces independent, untimed f64 truth files.
use ontobase_id::EntityId;
use ontobase_segment::{
    SegmentReader, attach_extensions, encode_segment,
    vector::{
        SearchBudget,
        v3::{
            MuveraConfig, PreparedCoarse, RerankPolicy, Slot, SlotField, SlotIndex, SlotRow,
            SlotSpec, encode_slots,
        },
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

fn numbers<const N: usize>(key: &str) -> Option<[u32; N]> {
    std::env::var(key).ok().map(|value| {
        value
            .split(',')
            .map(|n| n.parse().unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap()
    })
}

fn words<const N: usize, T>(p: &Path, decode: impl Fn([u8; N]) -> T) -> Vec<T> {
    let b = fs::read(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let (words, tail) = b.as_chunks::<N>();
    assert!(tail.is_empty());
    words.iter().copied().map(decode).collect()
}

fn inputs(dir: &Path, stem: &str, multi: bool, dim: usize) -> (Vec<FieldValue>, Vec<usize>) {
    let offsets = words(&dir.join(format!("{stem}.idx")), u64::from_le_bytes);
    assert_eq!(offsets.first(), Some(&0));
    let vector_file = dir.join(format!("{stem}.f32"));
    assert_eq!(
        fs::metadata(&vector_file).unwrap().len(),
        offsets.last().unwrap() * dim as u64 * 4
    );
    let data = words(&vector_file, f32::from_le_bytes);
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
    budget: SearchBudget,
) {
    let n = original_fdes.len();
    let mut log = BufWriter::new(fs::File::create_new(out.join("candidate-ceilings.tsv")).unwrap());
    let mut debug_scores = std::env::var_os("ONTOBASE_S10_DUMP_OSEG").map(|file| {
        BufWriter::new(fs::File::create_new(Path::new(&file).with_extension("scores.f64")).unwrap())
    });
    writeln!(
        log,
        "query\trate_pm\tnavigation_matches\tquantized_matches\tunquantized_matches\tvisible\tcap\tscored\tlinks\tscore_limit\tlink_limit\troute\toracle_ids\tlost_to_navigation\tgained_by_navigation"
    )
    .unwrap();
    assert_eq!(
        queries.len(),
        32,
        "diagnostics require the isolated calibration corpus"
    );
    for q in 0..32 {
        let prepared = PreparedCoarse::new(&field.spec, &queries[q]).unwrap();
        let q_fde = field.spec.coarse(&queries[q], true).unwrap();
        let quantized: Vec<f64> = (0..n)
            .map(|i| prepared.estimate(field, i as u32).unwrap())
            .collect();
        if let Some(scores) = &mut debug_scores {
            for score in &quantized {
                scores.write_all(&score.to_le_bytes()).unwrap();
            }
        }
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
            let cap = field
                .spec
                .rerank_limit(mask.len() as usize)
                .min(budget.max_rerank);
            let nav = field.candidates(&queries[q], &mask, cap, budget).unwrap();
            let full_codes = top(&quantized, cap);
            let full_fdes = top(&unquantized, cap);
            let contains = |ranked: &[(u32, f64)], id: u32| ranked.iter().any(|row| row.0 == id);
            let difference = |from: &[(u32, f64)], to: &[(u32, f64)]| {
                let items: Vec<_> = expected
                    .iter()
                    .copied()
                    .filter(|&(id, _)| contains(from, id) && !contains(to, id))
                    .collect();
                row_list(&items)
            };
            assert!(
                nav.scored <= budget.max_scores
                    && nav.links <= budget.max_links
                    && nav.hits.len() <= cap
            );
            writeln!(
                log,
                "{q}\t{rate}\t{}\t{}\t{}\t{}\t{cap}\t{}\t{}\t{}\t{}\t{:?}\t{}\t{}\t{}",
                overlap(&nav.hits, &expected),
                overlap(&full_codes, &expected),
                overlap(&full_fdes, &expected),
                mask.len(),
                nav.scored,
                nav.links,
                budget.max_scores,
                budget.max_links,
                nav.route,
                row_list(&expected),
                difference(&full_codes, &nav.hits),
                difference(&nav.hits, &full_codes)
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
    let output = fs::canonicalize(
        std::env::var_os("ONTOBASE_S10_OUTPUT")
            .expect("set ONTOBASE_S10_OUTPUT to a fresh output directory"),
    )
    .unwrap();
    assert!(!output.starts_with(fs::canonicalize(dir).unwrap()));
    let model = std::env::var("ONTOBASE_S10_MODEL").expect("multi, 256, 512, or 768");
    let multi = model == "multi";
    let ci = std::env::var_os("ONTOBASE_S10_CI").is_some();
    let calibration = std::env::var_os("ONTOBASE_S10_CALIBRATE").is_some();
    let diagnostics = std::env::var_os("ONTOBASE_S10_DIAGNOSE").is_some();
    let overrides = [
        "ONTOBASE_S10_MUVERA",
        "ONTOBASE_S10_BUDGET",
        "ONTOBASE_S10_DUMP_OSEG",
    ];
    assert!(
        calibration || diagnostics || overrides.iter().all(|key| std::env::var_os(key).is_none()),
        "release uses the product slot and search budget without overrides"
    );
    let dims = if ci {
        32
    } else if multi {
        128
    } else {
        768
    };
    let prefix = if multi { "multi" } else { "mrl" };
    if calibration || diagnostics {
        let meta = fs::metadata(dir.join(format!("{prefix}-query.idx"))).unwrap();
        assert_eq!(
            meta.len(),
            33 * 8,
            "calibration requires a directory with exactly 32 query records"
        );
    }
    let (docs, lengths) = inputs(dir, &format!("{prefix}-doc"), multi, dims);
    let (queries, qlens) = inputs(dir, &format!("{prefix}-query"), multi, dims);
    let n = docs.len();
    let mask_path = dir.join("masks.u32");
    let truth_path = dir.join(format!("{prefix}-truth.f64"));
    let pairs = (queries.len() * n) as u64;
    assert_eq!(fs::metadata(&mask_path).unwrap().len(), pairs * 4);
    assert_eq!(fs::metadata(&truth_path).unwrap().len(), pairs * 8);
    let masks = words(&mask_path, u32::from_le_bytes);
    let truth = words(&truth_path, f64::from_le_bytes);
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
    let geometry = numbers::<6>("ONTOBASE_S10_MUVERA");
    let spec = if let (true, Some([repeats, hash_bits, projection, minimum, per_mille, maximum])) =
        (multi, geometry)
    {
        SlotSpec::with_muvera(
            P,
            1,
            format,
            MuveraConfig {
                repeats,
                hash_bits,
                projection,
                rerank: RerankPolicy {
                    minimum,
                    per_mille,
                    maximum,
                },
            },
        )
        .unwrap()
    } else {
        SlotSpec::new(P, 1, format, None).unwrap()
    };
    let diagnose_candidates = multi && diagnostics;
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
    if let Some(dump) = std::env::var_os("ONTOBASE_S10_DUMP_OSEG") {
        let dump_path = std::path::absolute(dump).unwrap();
        let parent = fs::canonicalize(dump_path.parent().unwrap()).unwrap();
        assert!(parent.starts_with(&output));
        let mut segment_file = fs::File::create_new(dump_path).unwrap();
        segment_file.write_all(&segment.contents).unwrap();
    }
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
    let defaults = field.spec.search_budget();
    let [scores, links, rerank] = numbers("ONTOBASE_S10_BUDGET").unwrap_or([
        defaults.max_scores as u32,
        defaults.max_links as u32,
        defaults.max_rerank as u32,
    ]);
    assert!(scores <= 8192 && links <= 65_536);
    let budget = SearchBudget {
        max_scores: scores as usize,
        max_links: links as usize,
        max_rerank: rerank as usize,
    };
    if let Some(config) = field.spec.muvera_config() {
        println!(
            "persisted_muvera={},{},{},{},{},{}",
            config.repeats,
            config.hash_bits,
            config.projection,
            config.rerank.minimum,
            config.rerank.per_mille,
            config.rerank.maximum
        );
    }
    println!(
        "request_budget={scores},{links},{rerank} slot_digest={:02x?}",
        field.spec.digest()
    );
    if diagnose_candidates {
        diagnose(field, &fdes, &queries, &masks, &truth, &output, budget);
        return;
    }
    println!(
        "model={model} docs={n} build_s={:.3} coarse_bytes={} raw_bytes={} oseg_bytes={} sections={section_sizes:?}",
        t.elapsed().as_secs_f64(),
        field.coarse_bytes(),
        field.raw_bytes(),
        segment.contents.len()
    );
    println!("geometry={geometry:?} budget={budget:?}");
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
    let mut log =
        BufWriter::new(fs::File::create_new(output.join(format!("{model}-{run}.tsv"))).unwrap());
    writeln!(log,"model\trate_pm\tq\tround\tvisible\tmatches\tcoarse10\tcoarse_c\tann_us\texact_us\tscored\tlinks\treranked\tann_token_dots\tann_raw_bytes\tbrute_token_dots\troute\thits\tordered_hits\toracle_top10\tcoarse_ids\texact_top10\texact_order_ok\tmax_score_error_ratio\tcandidate_limit\tbrute_raw_bytes").unwrap();
    for rate in RATES {
        let size = n * rate / 1000;
        let cap = field
            .spec
            .rerank_limit(size)
            .min(budget.max_rerank)
            .min(budget.max_scores);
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
                    .take(if round == 0 { cap } else { 0 })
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
                let coarse = if size <= cap {
                    direct_coarse = field.candidates(q, &make_mask(), cap, budget).unwrap();
                    &direct_coarse.hits
                } else {
                    &shortlist
                };
                let coarse10 = overlap(&coarse[..coarse.len().min(K)], &reference);
                let coarse_matches = overlap(coarse, &reference);
                assert_eq!(res.reranked, shortlist.len());
                let read_tokens: usize =
                    shortlist.iter().map(|&(id, _)| lengths[id as usize]).sum();
                let all_tokens: usize = filter.iter().map(|&id| lengths[id as usize]).sum();
                writeln!(log,"{model}\t{rate}\t{qi}\t{round}\t{size}\t{}\t{coarse10}\t{coarse_matches}\t{at}\t{et}\t{}\t{}\t{}\t{}\t{}\t{}\t{:?}\t{}\t{}\t{}\t{}\t{}\t{}\t{max_score_error_ratio:e}\t{cap}\t{}",
                         overlap(&res.hits,&reference),res.scored,res.links,res.reranked,
                         read_tokens*qlens[qi],read_tokens*dims*4,all_tokens*qlens[qi],res.route,res.hits.len(),row_list(&res.hits),row_list(&reference),row_list(coarse), row_list(&exact), u8::from(exact_order_ok),all_tokens*dims*4).unwrap();
                assert!(
                    res.scored <= budget.max_scores
                        && res.links <= budget.max_links
                        && res.reranked <= cap
                );
            }
            log.flush().unwrap();
            println!("model={model} rate_pm={rate} round={round} source={run}");
        }
    }
}
