//! Per-edit independent differential tests for recursive and acyclic strata.
#[path = "differential/corpus.rs"]
mod corpus;
#[path = "differential/oracle.rs"]
mod oracle;
use corpus::{ALERT, Family, Rows, Slot, TIMES, corpus, edit, triple, word};
use ontobase_reasoner::{
    engine::{Budget, Engine, Span},
    program::Program,
};
use ontobase_traits::{ChangeKind, FactChange};
use oracle::{Projection, recompute};
use proptest::prelude::*;
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

#[derive(Default)]
struct Metrics {
    steps: usize,
    inserts: usize,
    retracts: usize,
    shortened: usize,
    plus: usize,
    minus: usize,
    peak_candidates: usize,
    peak_depth: usize,
    peak_bytes: usize,
    micros: Vec<u64>,
}

impl Metrics {
    fn merge(&mut self, mut other: Self) {
        self.steps += other.steps;
        self.inserts += other.inserts;
        self.retracts += other.retracts;
        self.shortened += other.shortened;
        self.plus += other.plus;
        self.minus += other.minus;
        self.peak_candidates = self.peak_candidates.max(other.peak_candidates);
        self.peak_depth = self.peak_depth.max(other.peak_depth);
        self.peak_bytes = self.peak_bytes.max(other.peak_bytes);
        self.micros.append(&mut other.micros);
    }
}

fn assert_stated(engine: &Engine, rows: &Rows, seed: u64, step: usize) {
    let expected: Projection = rows
        .iter()
        .map(|(&Slot(s, p, o, t), &end)| {
            (
                triple(s, p, o),
                Span {
                    start: TIMES[usize::from(t)],
                    end: end.map(|i| TIMES[usize::from(i)]),
                },
            )
        })
        .collect();
    let raw = engine.stated();
    let actual: Projection = raw
        .iter()
        .map(|r| {
            (
                ontobase_reasoner::program::Triple {
                    subject: r.subject,
                    predicate: r.predicate,
                    object: r.object,
                },
                Span::from(r.valid),
            )
        })
        .collect();
    assert_eq!(
        raw.len(),
        actual.len(),
        "duplicate Stated seed={seed} step={step}"
    );
    assert_eq!(actual, expected, "Stated seed={seed} step={step}");
}

fn trajectory(
    family: Family,
    seed: u64,
    words: impl Iterator<Item = u32>,
    program: &Program,
) -> Metrics {
    let nodes = 8 + (seed % 13) as u8;
    let mut rows = corpus(family, nodes);
    let mut engine = Engine::default();
    let budget = Budget::default();
    let baseline: Vec<_> = rows
        .iter()
        .map(|(&slot, &end)| FactChange {
            kind: ChangeKind::Insert,
            fact: slot.record(end),
        })
        .collect();
    engine.apply(program, &baseline, &budget).unwrap();
    let mut previous = recompute(family, nodes, &rows);
    assert_eq!(
        engine.inferred().into_iter().collect::<Projection>(),
        previous
    );
    let mut metrics = Metrics::default();
    for (step, word) in words.enumerate() {
        let change = edit(family, nodes, step, word, &mut rows);
        let stats = engine
            .apply(program, std::slice::from_ref(&change), &budget)
            .unwrap_or_else(|err| {
                panic!("family={family:?} seed={seed:#018x} step={step} word={word:#010x} {err}")
            });
        let expected = recompute(family, nodes, &rows);
        let raw = engine.inferred();
        let count = raw.len();
        let actual: Projection = raw.into_iter().collect();
        if count != actual.len() || actual != expected {
            panic!(
                "closure family={family:?} seed={seed:#018x} step={step} word={word:#010x} change={change:?} duplicate={} missing={:?} extra={:?}",
                count - actual.len(),
                expected.difference(&actual).next(),
                actual.difference(&expected).next()
            );
        }
        assert_stated(&engine, &rows, seed, step);
        // Replicate a downstream consumer of the engine's changed keys. Only
        // those keys may supply inserts/retractions to the publication batch.
        let mut after = previous.clone();
        after.retain(|(t, _)| !stats.touched.contains(t));
        for t in &stats.touched {
            after.extend(engine.inferred_for(t).into_iter().map(|span| (*t, span)));
        }
        // Equality of the two signed differences checks precise temporal
        // retractions, including split/coalesce effects on neighbouring spans.
        assert!(
            after
                .difference(&previous)
                .eq(expected.difference(&previous)),
            "net inserts family={family:?} seed={seed:#018x} step={step} word={word:#010x}"
        );
        assert!(
            previous
                .difference(&after)
                .eq(previous.difference(&expected)),
            "net retracts family={family:?} seed={seed:#018x} step={step} word={word:#010x}"
        );
        if (2..=3).contains(&step) {
            let witness = (
                triple(2, ALERT, 0),
                Span {
                    start: TIMES[0],
                    end: None,
                },
            );
            assert_eq!(
                actual.contains(&witness),
                step == 2,
                "alternative/final root"
            );
        }
        metrics.steps += 1;
        if change.kind == ChangeKind::Insert {
            metrics.inserts += 1;
        } else {
            metrics.retracts += 1;
        }
        if step == 4 || step == 7 {
            metrics.shortened += 1;
        }
        metrics.plus += expected.difference(&previous).count();
        metrics.minus += previous.difference(&expected).count();
        metrics.peak_candidates = metrics.peak_candidates.max(stats.candidates);
        metrics.peak_depth = metrics.peak_depth.max(stats.depth);
        metrics.peak_bytes = metrics.peak_bytes.max(stats.bytes);
        metrics.micros.push(stats.elapsed.as_micros() as u64);
        previous = expected;
    }
    metrics
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 32,
        failure_persistence: Some(Box::new(proptest::test_runner::FileFailurePersistence::WithSource("regressions"))),
        .. ProptestConfig::default()
    })]
    #[test]
    fn high_cycle_density(seed in any::<u64>(), edits in prop::collection::vec(any::<u32>(),64)) {
        trajectory(Family::Dense,seed,edits.into_iter(),&Family::Dense.program());
    }
    #[test]
    fn cross_ownership(seed in any::<u64>(), edits in prop::collection::vec(any::<u32>(),64)) {
        trajectory(Family::Ownership,seed,edits.into_iter(),&Family::Ownership.program());
    }
}

#[test]
#[ignore = "release acceptance: 100,000 verified non-no-op temporal edits"]
fn differential_100k_edits() {
    const STEPS: usize = 1_000;
    const SEEDS: usize = 100;
    let start = Instant::now();
    let workers = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .min(6);
    let cursor = AtomicUsize::new(0);
    let programs = [Family::Dense.program(), Family::Ownership.program()];
    println!(
        "100 seeds x 1000 real edits; SplitMix64 seed[i]=0x51a7ed0000000000+i; 50 dense directed cycles + 50 rooted cross-ownership; 8..=20 nodes; independent per-slice Warshall; endpoints={TIMES:?},infinity; workers={workers}"
    );
    let summaries = std::thread::scope(|scope| {
        let mut jobs = Vec::new();
        for _ in 0..workers {
            jobs.push(scope.spawn(|| {
                let mut both = [Metrics::default(),Metrics::default()];
                loop {
                    let i = cursor.fetch_add(1,Ordering::Relaxed);
                    if i>=SEEDS { break; }
                    let family = [Family::Dense,Family::Ownership][i%2];
                    let seed = 0x51a7_ed00_0000_0000+i as u64;
                    let mut rng = seed;
                    let m = trajectory(family,seed,(0..STEPS).map(|_|word(&mut rng)), &programs[i%2]);
                    println!("seed={seed:016x} family={family:?} verified_steps={} inserts={} retracts={} inferred_net_plus={} inferred_net_minus={} differences=0",m.steps,m.inserts,m.retracts,m.plus,m.minus);
                    both[i%2].merge(m);
                }
                both
            }));
        }
        jobs.into_iter()
            .map(|j| j.join().unwrap())
            .collect::<Vec<_>>()
    });
    let mut totals = [Metrics::default(), Metrics::default()];
    for pair in summaries {
        for (total, summary) in totals.iter_mut().zip(pair) {
            total.merge(summary);
        }
    }
    for (family, m) in [Family::Dense, Family::Ownership]
        .into_iter()
        .zip(&mut totals)
    {
        assert_eq!(m.steps, SEEDS / 2 * STEPS);
        assert_eq!(m.inserts + m.retracts, m.steps);
        assert!(m.plus > 0 && m.minus > 0 && m.shortened >= SEEDS);
        m.micros.sort_unstable();
        println!(
            "family={family:?} real_edits={} scripted_shortenings={} apply_p50_us={} apply_p95_us={} peak_candidates={} peak_depth={} peak_accounted_work_bytes={} projection_differences=0 net_delta_differences=0",
            m.steps,
            m.shortened,
            m.micros[m.steps / 2],
            m.micros[m.steps * 95 / 100],
            m.peak_candidates,
            m.peak_depth,
            m.peak_bytes
        );
    }
    println!(
        "verified_edits={} wall_seconds={:.3}",
        SEEDS * STEPS,
        start.elapsed().as_secs_f64()
    );
}
