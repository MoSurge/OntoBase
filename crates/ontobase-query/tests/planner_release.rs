//! Run in isolation with --release --test planner_release -- --ignored --nocapture.
use std::hint::black_box;
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

use ontobase_id::{EntityId, NodeId};
use ontobase_query::planner::{Pattern, PlanScope, Planner, PlannerConfig, Slot, Stop, Template};
use ontobase_traits::{BranchName, EncodedValue, PredId, SchemaEpoch, TenantId};

fn scope() -> PlanScope {
    PlanScope {
        branch: BranchName {
            tenant: TenantId(1),
            name: Arc::from("bench"),
        },
        schema: SchemaEpoch(2),
        rules: [13; 32],
    }
}

fn chain(n: u8, first_predicate: u32) -> Template {
    Template::new(
        (0..n)
            .map(|i| Pattern {
                subject: if i == 0 {
                    Slot::Param(0)
                } else {
                    Slot::Var(i - 1)
                },
                predicate: PredId::new(first_predicate + u32::from(i)),
                object: Slot::Var(i),
            })
            .collect(),
    )
    .unwrap()
}

fn measure(
    planner: &Planner,
    scope: &PlanScope,
    templates: &[Template],
    samples: &mut Vec<u64>,
    count: usize,
) {
    for i in 0..count {
        let param = EncodedValue::node(NodeId::Entity(EntityId::new(1, i as u64).unwrap()));
        let template = &templates[i % templates.len()];
        let start = Instant::now();
        let plan = planner
            .prepare(black_box(scope), black_box(template), &[])
            .unwrap();
        black_box(plan.bind(black_box(&[param])).unwrap());
        let elapsed = start.elapsed();
        assert!(plan.cache_hit);
        samples.push(elapsed.as_nanos() as u64);
    }
}

fn pct(sorted: &[u64], n: usize) -> u64 {
    sorted[(sorted.len() * n).div_ceil(100) - 1]
}

#[test]
#[ignore = "Release planner latency and concurrent egglog contention acceptance"]
fn compile_latency_under_concurrent_saturation() {
    let scope = scope();
    let planner = Planner::new(PlannerConfig::default()).unwrap();
    let templates: Vec<_> = (0..32).map(|i| chain(1 + (i % 2) as u8, 3 * i)).collect();
    let mut cold = Vec::new();
    for i in 0..10_000 {
        let unique = chain(1 + (i % 2) as u8, 1000 + i);
        let start = Instant::now();
        let prepared = black_box(planner.prepare(&scope, &unique, &[]).unwrap());
        cold.push(start.elapsed().as_nanos() as u64);
        assert!(!prepared.cache_hit);
    }
    cold.sort_unstable();
    for template in &templates {
        planner.prepare(&scope, template, &[]).unwrap();
    }
    measure(&planner, &scope, &templates, &mut Vec::new(), 20_000);
    assert_eq!(planner.optimizer_submissions(), 0);

    let triple = Template::new(
        (0..3)
            .map(|i| Pattern {
                subject: Slot::Var(2 * i),
                predicate: PredId::new(i.into()),
                object: Slot::Var(2 * i + 1),
            })
            .collect(),
    )
    .unwrap();
    let example = planner.prepare(&scope, &triple, &[10_000, 100, 1]).unwrap();
    println!(
        "three disconnected atoms: estimates=[10000,100,1], physical order={:?}, stop={:?}, actual constructor e-nodes={}",
        example.order(),
        example.stop(),
        example.enodes()
    );
    assert_eq!(example.order(), [2, 1, 0]);
    assert_eq!(example.enodes(), 6);

    let complex = chain(64, 2000);
    let estimates: Vec<_> = (1..=64).rev().map(|i| i * 100).collect();
    let mut idle = Vec::new();
    let mut loaded = Vec::new();
    let mut stops = [0; 4];
    const ROUNDS: usize = 10;
    const SAMPLES: usize = 150_000;
    for round in 0..ROUNDS {
        if round % 2 == 0 {
            measure(&planner, &scope, &templates, &mut idle, SAMPLES);
        }
        let barrier = Barrier::new(4);
        let done = AtomicBool::new(false);
        thread::scope(|threads| {
            let mut producers = Vec::new();
            for _ in 0..3 {
                producers.push(threads.spawn(|| {
                    let mut counts = [0; 4];
                    // Warm admission and the processor before sampling.
                    planner.prepare(&scope, &complex, &estimates).unwrap();
                    barrier.wait();
                    while !done.load(Ordering::Acquire) {
                        let result = planner.prepare(&scope, &complex, &estimates).unwrap();
                        counts[3] += result.enodes();
                        match result.stop() {
                            Stop::Deadline => counts[0] += 1,
                            Stop::Busy => {
                                counts[1] += 1;
                                thread::sleep(Duration::from_micros(150));
                            }
                            _ => counts[2] += 1,
                        }
                        black_box(result);
                    }
                    counts
                }));
            }
            barrier.wait();
            measure(&planner, &scope, &templates, &mut loaded, SAMPLES);
            done.store(true, Ordering::Release);
            for producer in producers {
                for (sum, count) in stops.iter_mut().zip(producer.join().unwrap()) {
                    *sum += count;
                }
            }
        });
        if round % 2 == 1 {
            measure(&planner, &scope, &templates, &mut idle, SAMPLES);
        }
    }
    idle.sort_unstable();
    loaded.sort_unstable();
    println!(
        "cold compile ns (10000 unique templates): p50={} p95={} p99={} max={}",
        pct(&cold, 50),
        pct(&cold, 95),
        pct(&cold, 99),
        cold.last().unwrap()
    );
    for (name, samples) in [("idle", &idle), ("pressure", &loaded)] {
        println!(
            "{name} prepared point/two-hop lookup + bind ns ({} individual queries): p50={} p95={} p99={} max={}",
            samples.len(),
            pct(samples, 50),
            pct(samples, 95),
            pct(samples, 99),
            samples.last().unwrap()
        );
    }
    let ratio = pct(&loaded, 99) as f64 / pct(&idle, 99) as f64;
    println!(
        "3 concurrent OLAP producers, 64 atoms, 10000 e-nodes / 5 ms cap; accepted={} deadline={} busy={} completed={} observed e-nodes={} OLTP p99 ratio={ratio:.4}",
        planner.optimizer_submissions(),
        stops[0],
        stops[1],
        stops[2],
        stops[3]
    );
    assert!(stops[0] > 0 && stops[1] > 0 && stops[3] > 0);
    for samples in [&cold, &idle, &loaded] {
        assert!(pct(samples, 99) < 100_000);
    }
    assert!(ratio <= 1.10);
}
