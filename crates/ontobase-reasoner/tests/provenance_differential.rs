//! Compare incremental support bags and every caller's explained closure to
//! an independent, exhaustive source-graph oracle after every real edit.
#[path = "provenance_differential/corpus.rs"]
mod corpus;
#[path = "provenance_differential/reference.rs"]
mod reference;
use corpus::*;
use ontobase_reasoner::{
    engine::{Budget, Engine},
    explain::{Evidence, ExplainOptions, RankedProof},
    program::Program,
    semiring::Dyadic,
};
use ontobase_traits::{ChangeKind, FactChange, TimestampNs};
use proptest::prelude::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufWriter, Write},
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

const ROLES: [u8; 3] = [0, 1, 3];

/// Inspect the returned tree itself, including each branch's business-time
/// intersection. A sanitized summary must not hide extra private tree leaves.
fn check_tree(proof: &RankedProof, role: u8, at: TimestampNs) {
    let mut leaves = BTreeSet::new();
    let mut nodes = vec![proof.tree.as_ref()];
    while let Some(node) = nodes.pop() {
        let mut start = TimestampNs(i64::MIN);
        let mut end: Option<TimestampNs> = None;
        for premise in &node.premises {
            let valid = match premise {
                Evidence::Stated(row) => {
                    assert!(granted(&row.handle, role));
                    leaves.insert(row.handle.id);
                    row.valid
                }
                Evidence::Inferred(child) => {
                    nodes.push(child.as_ref());
                    child.valid
                }
            };
            start = start.max(valid.start());
            if let Some(t) = valid.end() {
                end = Some(end.map_or(t, |old| old.min(t)));
            }
        }
        assert_eq!((node.valid.start(), node.valid.end()), (start, end));
        assert!(start <= at && end.is_none_or(|upper| at < upper));
    }
    assert!(leaves.into_iter().eq(proof.leaves.iter().copied()));
}

fn audit(engine: &Engine, family: Family, slots: &[Slot], step: usize) -> usize {
    let budget = Budget::default();
    let options = ExplainOptions {
        top_k: 128,
        ..Default::default()
    };
    let mut proof_count = 0;
    for at in TIMES {
        let paths = reference::solve(family, slots, at);
        let bags = reference::direct_supports(family, slots, at, &paths);
        for (i, (paths, expected)) in paths.iter().zip(bags).enumerate() {
            let target = family.head(i);
            let time = TimestampNs(at);
            let score = engine.materialized_scores(target, time);
            let optimum = reference::best(paths.iter()).map(|p| p.scores());
            assert_eq!(score, optimum, "materialized target={i} at={at}");
            if matches!(step, 0 | 2) {
                // Every edge on the initial clique has unit transfer. A strong
                // external root drops below the surviving weak root or vanishes.
                // An old high score circulating through any cycle is incorrect.
                let score = score.unwrap();
                let half = Dyadic::from_parts(1, 1).unwrap();
                assert_eq!(
                    (&score.viterbi, &score.godel, &score.tropical),
                    (&half, &half, &half)
                );
            }
            match engine.support_counts(target, time) {
                Some(bag) => {
                    assert_eq!(
                        bag.scores, expected.scores,
                        "direct score counts target={i} at={at}"
                    );
                    assert_eq!(
                        bag.policies, expected.policies,
                        "direct policy counts target={i} at={at}"
                    );
                }
                None => assert!(expected.scores.is_empty() && expected.policies.is_empty()),
            }
            for role in ROLES {
                let authorized = || paths.iter().filter(|p| p.policy & !role == 0);
                let actual = engine
                    .explain_authorized(target, time, |h| granted(h, role), &options, &budget)
                    .unwrap();
                let Some(best) = reference::best(authorized()) else {
                    assert!(
                        actual.is_none(),
                        "unrooted/invisible proof target={i} at={at} role={role}"
                    );
                    continue;
                };
                let response = actual.expect("authorized path");
                assert!(response.complete, "all simple proofs fit in this corpus");
                assert_eq!(
                    response.scores,
                    best.scores(),
                    "visible scores target={i} at={at} role={role}"
                );
                let mut witness_counts = BTreeMap::new();
                let mut score_counts = BTreeMap::new();
                for p in authorized() {
                    *score_counts.entry(p.weight.scores()).or_insert(0u64) += 1;
                    *witness_counts
                        .entry((
                            reference::leaves(p.leaf_bits),
                            p.weight.scores(),
                            reference::trust(p.leaf_bits),
                        ))
                        .or_insert(0usize) += 1;
                }
                assert_eq!(response.score_counts.len(), score_counts.len());
                assert_eq!(
                    response
                        .score_counts
                        .into_iter()
                        .collect::<BTreeMap<_, _>>(),
                    score_counts,
                    "authorized score bag target={i} at={at} role={role}"
                );
                let mut actual_counts = BTreeMap::new();
                for p in &response.proofs {
                    check_tree(p, role, time);
                    *actual_counts
                        .entry((p.leaves.clone(), p.scores.clone(), p.trust))
                        .or_insert(0usize) += 1;
                }
                assert_eq!(
                    actual_counts, witness_counts,
                    "visible proofs target={i} at={at} role={role}"
                );
                let (counts, minimal) = reference::monomials(authorized());
                assert_eq!(response.monomials.len(), minimal.len());
                assert_eq!(
                    response.monomial_counts, counts,
                    "authorized monomial bag target={i} at={at} role={role}"
                );
                assert_eq!(
                    response.monomials.into_iter().collect::<BTreeSet<_>>(),
                    minimal,
                    "read absorption target={i} at={at} role={role}"
                );
                proof_count += response.proofs.len();
            }
        }
    }
    proof_count
}

#[derive(Default)]
struct Metrics {
    insert: usize,
    retract: usize,
    confidence: usize,
    policy: usize,
    interval: usize,
    inverse: usize,
    proofs: usize,
    micros: Vec<u64>,
}

fn trajectory(
    family: Family,
    seed: u64,
    program: &Program,
    words: impl Iterator<Item = u32>,
) -> Metrics {
    let mut cases = std::env::var_os("ONTOBASE_BENCH_CASES").map(|dir| {
        let path = std::path::PathBuf::from(dir).join(format!("{seed:016x}.csv"));
        BufWriter::new(std::fs::File::create(path).unwrap())
    });
    let mut rows = slots(seed);
    let mut engine = Engine::default();
    let initial = rows
        .iter()
        .enumerate()
        .filter_map(|(i, &slot)| {
            Some(FactChange {
                kind: ChangeKind::Insert,
                fact: fact(family, i, slot, slot.value?),
            })
        })
        .collect::<Vec<_>>();
    let budget = Budget::default();
    engine.apply(program, &initial, &budget).unwrap();
    let mut metrics = Metrics::default();
    let mut undo = None;
    for (step, word) in words.enumerate() {
        let (pos, next) = if let Some(reversal) = undo.take() {
            metrics.inverse += 1;
            reversal
        } else {
            let edit = next_edit(&rows, step, word);
            if step >= 8 && step % 8 == 0 {
                undo = Some((edit.0, rows[edit.0].value));
            }
            edit
        };
        let old = rows[pos].value;
        match (old, next) {
            (None, Some(_)) => metrics.insert += 1,
            (Some(_), None) => metrics.retract += 1,
            (Some(a), Some(b)) if a.q != b.q => metrics.confidence += 1,
            (Some(a), Some(b)) if a.policy != b.policy => metrics.policy += 1,
            (Some(a), Some(b)) if a.short != b.short => metrics.interval += 1,
            _ => panic!("no source change, seed={seed} step={step}"),
        }
        let edit = change(family, &mut rows, pos, next);
        let start = Instant::now();
        engine
            .apply(program, std::slice::from_ref(&edit), &budget)
            .unwrap_or_else(|e| panic!("seed={seed:016x} step={step} {e}"));
        let elapsed = start.elapsed();
        metrics.micros.push(elapsed.as_micros() as u64);
        // Keep the seed and exact edit on failure even in the parallel release run.
        let verified = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            audit(&engine, family, &rows, step)
        }));
        match verified {
            Ok(count) => {
                metrics.proofs += count;
                if let Some(writer) = &mut cases {
                    // Include the exact new support payload. Absent fields mean retraction.
                    let (q, policy, short) = next.map_or((-1, -1, -1), |v| {
                        (i16::from(v.q), i16::from(v.policy), i16::from(v.short))
                    });
                    writeln!(writer,"{seed:016x},{family:?},{step},{word},{pos},{q},{policy},{short},{},{count},0",elapsed.as_nanos()).unwrap();
                }
            }
            Err(e) => {
                eprintln!(
                    "family={family:?} seed={seed:016x} step={step} word={word:08x} slot={pos} old={old:?} new={next:?}"
                );
                std::panic::resume_unwind(e);
            }
        }
    }
    if let Some(mut writer) = cases {
        writer.flush().unwrap();
    }
    assert_eq!(
        metrics.insert + metrics.retract + metrics.confidence + metrics.policy + metrics.interval,
        metrics.micros.len()
    );
    metrics
}

proptest! {
    #![proptest_config(ProptestConfig{
        cases:32, failure_persistence:Some(Box::new(proptest::test_runner::FileFailurePersistence::WithSource("regressions"))),
        ..ProptestConfig::default()
    })]
    #[test]
    fn dense_cycles_metadata_and_permissions(seed in any::<u64>(), edits in prop::collection::vec(any::<u32>(),64)) {
        trajectory(Family::Dense,seed,&Family::Dense.program(),edits.into_iter());
    }
    #[test]
    fn mutual_ownership_metadata_and_permissions(seed in any::<u64>(), edits in prop::collection::vec(any::<u32>(),64)) {
        trajectory(Family::MutualOwnership,seed,&Family::MutualOwnership.program(),edits.into_iter());
    }
}

#[test]
fn strong_root_falls_back_at_every_vertex_of_a_240_edge_recursive_component() {
    const ORDER: usize = 16;
    let family = Family::MutualOwnership;
    let program = family.program();
    let budget = Budget::default();
    let strong = Value {
        q: 7,
        policy: 1,
        short: false,
    };
    let weak = Value {
        q: 4,
        policy: 0,
        short: false,
    };
    let transfer = Value {
        q: 8,
        policy: 0,
        short: false,
    };
    let mut slots = vec![
        Slot {
            source: Source::Root { node: 0, kind: 0 },
            late: false,
            value: Some(strong),
        },
        Slot {
            source: Source::Root { node: 7, kind: 1 },
            late: false,
            value: Some(weak),
        },
    ];
    for from in 0..ORDER {
        for to in 0..ORDER {
            if from != to {
                slots.push(Slot {
                    source: Source::Edge { from, to },
                    late: false,
                    value: Some(transfer),
                });
            }
        }
    }
    let mut engine = Engine::default();
    let initial = slots
        .iter()
        .enumerate()
        .map(|(i, &slot)| FactChange {
            kind: ChangeKind::Insert,
            fact: fact(family, i, slot, slot.value.unwrap()),
        })
        .collect::<Vec<_>>();
    engine.apply(&program, &initial, &budget).unwrap();
    for (updated, q_by_slice) in [
        (Some(Value { q: 2, ..strong }), [4, 4]),
        (
            Some(Value {
                short: true,
                ..strong
            }),
            [7, 4],
        ),
        (None, [4, 4]),
        (Some(strong), [7, 7]),
    ] {
        let delta = change(family, &mut slots, 0, updated);
        engine.apply(&program, &[delta], &budget).unwrap();
        for (at, q) in TIMES.into_iter().zip(q_by_slice) {
            for i in 0..ORDER {
                let best = engine
                    .materialized_scores(family.head(i), TimestampNs(at))
                    .unwrap();
                let p = Dyadic::from_parts(q, 3).unwrap();
                assert_eq!((&best.viterbi, &best.godel), (&p, &p));
                assert_eq!(best.tropical, Dyadic::from_parts(8 - q, 3).unwrap());
                let direct = engine
                    .support_counts(family.head(i), TimestampNs(at))
                    .unwrap();
                let has_strong = i == 0 && slots[0].at(at).is_some();
                assert_eq!(
                    direct.scores.values().sum::<u64>(),
                    15 + u64::from(i == 7) + u64::from(has_strong)
                );
            }
        }
    }
}

#[test]
#[ignore = "release: 100,000 real edits, all exact confidence scores, policy bags & visible proofs"]
fn provenance_100k_edits() {
    measured_edits(100, 1000);
}

#[test]
#[ignore = "scaled seeded provenance benchmark"]
fn provenance_ci_edits() {
    measured_edits(4, 64);
}

fn measured_edits(seeds: usize, steps: usize) {
    let root = std::env::var("ONTOBASE_BENCH_SEED")
        .ok()
        .map(|s| s.parse::<u64>().unwrap())
        .unwrap_or(0);
    let base = 0x6c11_0000_0000_0000 ^ root;
    let start = Instant::now();
    let workers = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .min(8);
    println!(
        "seeds={seeds} steps={steps} SplitMix64({base:#x}+i), even=dense self-recursive predicate, odd=two mutually recursive holdings predicates; nodes=4 with initial complete directed graph (12 directed edges), 19 physical slots, two valid-time slices and three authorization roles; exact independent vertex-simple path enumeration, integer products in 1/262144, holdings root-4 rule weight 5/8 and independent cost 2; workers={workers}"
    );
    let counter = AtomicUsize::new(0);
    let programs = [Family::Dense.program(), Family::MutualOwnership.program()];
    let mut runs = std::thread::scope(|scope| {
        let mut jobs = Vec::new();
        for _ in 0..workers {
            jobs.push(scope.spawn(|| {
                let mut out = Vec::new();
                loop {
                    let i = counter.fetch_add(1, Ordering::Relaxed);
                    if i >= seeds {
                        break;
                    }
                    let seed = base.wrapping_add(i as u64);
                    let mut rng = seed;
                    let m = trajectory(
                        [Family::Dense, Family::MutualOwnership][i % 2],
                        seed,
                        &programs[i % 2],
                        (0..steps).map(|_| word(&mut rng)),
                    );
                    out.push((i, seed, m));
                }
                out
            }));
        }
        jobs.into_iter()
            .flat_map(|j| j.join().unwrap())
            .collect::<Vec<_>>()
    });
    runs.sort_by_key(|(i, _, _)| *i);
    let mut totals = [Metrics::default(), Metrics::default()];
    for (i, seed, mut m) in runs {
        println!(
            "seed={seed:016x} edits={} inserts={} retracts={} confidence={} policy={} shorten_or_extend={} inverse_edits={} authorized_proofs={} differences=0",
            m.micros.len(),
            m.insert,
            m.retract,
            m.confidence,
            m.policy,
            m.interval,
            m.inverse,
            m.proofs
        );
        let t = &mut totals[i % 2];
        t.insert += m.insert;
        t.retract += m.retract;
        t.confidence += m.confidence;
        t.policy += m.policy;
        t.interval += m.interval;
        t.inverse += m.inverse;
        t.proofs += m.proofs;
        t.micros.append(&mut m.micros);
    }
    for (family, mut t) in [Family::Dense, Family::MutualOwnership]
        .into_iter()
        .zip(totals)
    {
        let n = t.micros.len();
        let per_family = seeds / 2;
        assert_eq!(n, per_family * steps);
        assert!(
            t.insert > 0
                && t.retract > 0
                && t.confidence > 0
                && t.policy > 0
                && t.interval > 0
                && t.inverse > 0
        );
        t.micros.sort_unstable();
        println!(
            "family={family:?} verified_edits={n} inserts={} retracts={} confidence={} policy={} shorten_or_extend={} inverse_edits={} strong_root_downgrades={per_family} strong_root_removals={per_family} authorized_proofs={} apply_p50_us={} apply_p95_us={} differences=0",
            t.insert,
            t.retract,
            t.confidence,
            t.policy,
            t.interval,
            t.inverse,
            t.proofs,
            t.micros[n / 2],
            t.micros[n * 95 / 100]
        );
    }
    println!(
        "verified_edits={} materialized_key_slices={} authorized_key_slice_role_checks={} wall_seconds={:.3} differences=0",
        seeds * steps,
        seeds * steps * NODES * TIMES.len(),
        seeds * steps * NODES * TIMES.len() * ROLES.len(),
        start.elapsed().as_secs_f64()
    );
}
