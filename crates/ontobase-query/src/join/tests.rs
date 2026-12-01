use std::{collections::BTreeMap, sync::Arc, time::Duration};

use super::{Atom, FreeJoinExec, JoinContext, JoinOptions, Probe, Relation, RowStream, Term};
use arrow::{
    array::{Array, BinaryArray, Int64Array, UInt8Array, UInt64Array},
    record_batch::RecordBatch,
};
use datafusion_execution::TaskContext;
use datafusion_physical_plan::ExecutionPlan;
use futures_util::{TryStreamExt, stream};
use ontobase_id::EntityId;
use ontobase_traits::*;

#[path = "tests/benchmark.rs"]
mod benchmark;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
}
fn n(id: u64) -> NodeId {
    NodeId::Entity(EntityId::new(1, id).unwrap())
}
fn p(i: u32) -> PredId {
    PredId::new(i)
}
fn c(i: u64) -> Term {
    Term::Const(EncodedValue::node(n(i)))
}
fn atom(id: u8, subject: Term, predicate: u32, object: Term) -> Atom {
    Atom {
        id,
        subject,
        predicate: p(predicate),
        object,
    }
}
fn edge(id: u64, s: u64, pred: u32, o: u64, start: i64, end: Option<i64>) -> FactRecord {
    FactRecord {
        handle: FactHandle {
            id: FactId::new(1, id).unwrap(),
            tenant: TenantId(1),
            namespace: "public".into(),
            kind: FactKind::Stated,
            trust: TrustTier::SystemVerified,
            policy_tags: Arc::new(PolicyTagSet::new()),
        },
        subject: n(s),
        predicate: p(pred),
        object: EncodedValue::node(n(o)),
        valid: ValidInterval::new(TimestampNs(start), end.map(TimestampNs)).unwrap(),
        confidence: Confidence::ONE,
        props_ref: None,
    }
}
struct Rows(Vec<FactRecord>);
#[async_trait]
impl Relation for Rows {
    fn estimate(&self, probe: Probe) -> Option<usize> {
        Some(
            self.0
                .iter()
                .filter(|r| {
                    probe.subject.is_none_or(|s| s == r.subject)
                        && probe.object.is_none_or(|o| o == r.object)
                })
                .count(),
        )
    }
    async fn scan(&self, probe: Probe, limits: &JoinContext) -> Result<RowStream> {
        limits.visit(self.0.len())?;
        let rows = self
            .0
            .iter()
            .filter(|r| {
                r.predicate == probe.predicate
                    && probe.subject.is_none_or(|s| s == r.subject)
                    && probe.object.is_none_or(|o| o == r.object)
            })
            .cloned()
            .map(Ok)
            .collect::<Vec<_>>();
        Ok(Box::pin(stream::iter(rows)))
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Ord, PartialOrd, Default)]
struct Answer {
    vars: BTreeMap<u8, EncodedValue>,
    evidence: BTreeMap<u8, (u64, u8)>,
    start: i64,
    end: Option<i64>,
    trust: u8,
}
fn answers(batches: &[RecordBatch]) -> Vec<Answer> {
    let mut out = Vec::new();
    for batch in batches {
        let schema = batch.schema();
        for row in 0..batch.num_rows() {
            let mut a = Answer::default();
            for (field, column) in schema.fields().iter().zip(batch.columns()) {
                let name = field.name().as_str();
                let col = column.as_any();
                match name {
                    "valid_start_ns" => {
                        a.start = col.downcast_ref::<Int64Array>().unwrap().value(row)
                    }
                    "valid_end_ns" => {
                        let end = col.downcast_ref::<Int64Array>().unwrap();
                        a.end = end.is_valid(row).then(|| end.value(row));
                    }
                    "trust_tier" => a.trust = col.downcast_ref::<UInt8Array>().unwrap().value(row),
                    _ if name.starts_with("fact_id_") => {
                        a.evidence.entry(name[8..].parse().unwrap()).or_default().0 =
                            col.downcast_ref::<UInt64Array>().unwrap().value(row)
                    }
                    _ if name.starts_with("fact_kind_") => {
                        a.evidence.entry(name[10..].parse().unwrap()).or_default().1 =
                            col.downcast_ref::<UInt8Array>().unwrap().value(row)
                    }
                    _ => {
                        a.vars.insert(
                            name.strip_prefix('v').unwrap().parse().unwrap(),
                            EncodedValue::from_bytes(
                                col.downcast_ref::<BinaryArray>().unwrap().value(row),
                            )
                            .unwrap(),
                        );
                    }
                }
            }
            out.push(a);
        }
    }
    out.sort();
    out
}
// Independent row-at-a-time nested-loop interpreter, with no indices or degree decisions.
fn reference(atoms: &[Atom], rows: &[FactRecord]) -> Vec<Answer> {
    let mut answers = vec![Answer {
        start: i64::MIN,
        ..Default::default()
    }];
    for atom in atoms {
        let mut next = Vec::new();
        for prefix in answers {
            'row: for row in rows.iter().filter(|r| r.predicate == atom.predicate) {
                let mut a = prefix.clone();
                for (term, value) in [
                    (atom.subject, EncodedValue::node(row.subject)),
                    (atom.object, row.object),
                ] {
                    match term {
                        Term::Var(i) if a.vars.insert(i, value).is_some_and(|old| old != value) => {
                            continue 'row;
                        }
                        Term::Const(c) if c != value => continue 'row,
                        _ => {}
                    }
                }
                a.start = a.start.max(row.valid.start().0);
                if let Some(end) = row.valid.end() {
                    a.end = Some(a.end.map_or(end.0, |old| old.min(end.0)));
                }
                if a.end.is_some_and(|end| end <= a.start) {
                    continue;
                }
                a.trust = a.trust.max(row.handle.trust as u8);
                a.evidence.insert(
                    atom.id,
                    (
                        u64::from_be_bytes(row.handle.id.to_be_bytes()),
                        row.handle.kind as u8,
                    ),
                );
                next.push(a);
            }
        }
        answers = next;
    }
    answers.sort();
    answers
}
async fn run(
    plan: &FreeJoinExec,
    task: &Arc<TaskContext>,
) -> datafusion_common::Result<Vec<RecordBatch>> {
    plan.execute(0, task.clone())?.try_collect().await
}
#[test]
fn bag_cycles_intervals_literals_and_permutations_match_an_independent_interpreter() {
    use Term::Var as v;
    runtime().block_on(async {
        let mut seed = 0x6422_5324_33ea_502du64;
        let mut random = |n| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let patterns = [
            vec![
                atom(7, v(20), 1, v(21)),
                atom(1, v(21), 2, v(22)),
                atom(9, v(22), 1, v(20)),
            ],
            vec![
                atom(2, c(1), 1, v(0)),
                atom(1, c(1), 1, v(0)),
                atom(3, v(0), 2, v(0)),
            ],
            vec![atom(1, v(0), 1, v(1)), atom(4, c(0), 2, v(3))],
            vec![atom(8, v(9), 1, v(10)), atom(2, v(10), 2, c(2))],
        ];
        let task = Arc::new(TaskContext::default());
        for _ in 0..30 {
            let mut rows = vec![
                edge(0, 1, 1, 2, 0, Some(4)),
                edge(1, 2, 2, 2, 2, None),
                edge(2, 1, 1, 2, 4, Some(8)),
                edge(3, 2, 1, 1, 0, Some(4)),
            ];
            for id in 4..27 {
                let start = random(6) as i64 - 3;
                let mut row = edge(
                    id,
                    random(4),
                    1 + random(2) as u32,
                    random(4),
                    start,
                    Some(start + 1 + random(6) as i64),
                );
                if random(5) == 0 {
                    row.object = EncodedValue::int64(2);
                }
                if random(2) == 0 {
                    row.handle.kind = FactKind::Inferred;
                    row.handle.trust = TrustTier::ExternalUntrusted;
                }
                rows.push(row);
            }
            let source = Arc::new(Rows(rows));
            for atoms in &patterns {
                let expected = reference(atoms, &source.0);
                for aware in [true, false] {
                    let mut order = atoms.clone();
                    if aware {
                        order.reverse();
                    }
                    let options = JoinOptions {
                        degree_aware: aware,
                        batch_rows: 3,
                        ..JoinOptions::default()
                    };
                    let plan = FreeJoinExec::try_new(order, source.clone(), options).unwrap();
                    assert_eq!(answers(&run(&plan, &task).await.unwrap()), expected);
                }
            }
        }
    });
}

struct Stalled;
#[async_trait]
impl Relation for Stalled {
    fn estimate(&self, _: Probe) -> Option<usize> {
        None
    }
    async fn scan(&self, _: Probe, _: &JoinContext) -> Result<RowStream> {
        std::future::pending().await
    }
}

#[test]
fn empty_third_domain_rejects_prefix_before_multiplying_duplicate_witnesses() {
    runtime().block_on(async {
        let source = Arc::new(Rows((0..40).map(|i| edge(i, 1, 1, 2, 0, None)).collect()));
        let atoms = vec![
            atom(0, c(1), 1, Term::Var(0)),
            atom(1, c(1), 1, Term::Var(0)),
            atom(2, c(1), 2, Term::Var(0)),
        ];
        // A left-deep implementation exploring the 40 x 40 binary intermediate
        // would exhaust the probe/work budget before discovering predicate 2.
        let plan = FreeJoinExec::try_new(
            atoms,
            source,
            JoinOptions {
                max_visits: 120,
                max_probes: 3,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            run(&plan, &Arc::new(TaskContext::default()))
                .await
                .unwrap()
                .is_empty()
        );
    });
}

#[test]
fn execution_has_memory_visit_probe_row_and_pending_io_deadlines() {
    runtime().block_on(async {
        let atoms = vec![atom(0, c(1), 1, Term::Var(2))];
        let task = Arc::new(TaskContext::default());
        let rows = Arc::new(Rows(vec![
            edge(1, 1, 1, 2, 0, None),
            edge(2, 1, 1, 3, 0, None),
        ]));
        for opts in [
            JoinOptions {
                max_bytes: 1,
                ..Default::default()
            },
            JoinOptions {
                max_probes: 0,
                ..Default::default()
            },
            JoinOptions {
                max_visits: 1,
                ..Default::default()
            },
            JoinOptions {
                max_rows: 1,
                ..Default::default()
            },
        ] {
            let plan = FreeJoinExec::try_new(atoms.clone(), rows.clone(), opts).unwrap();
            assert!(
                run(&plan, &task)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("limit")
            );
            assert_eq!(task.memory_pool().reserved(), 0);
        }
        let plan = FreeJoinExec::try_new(
            atoms,
            Arc::new(Stalled),
            JoinOptions {
                timeout: Duration::from_millis(20),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            run(&plan, &task)
                .await
                .unwrap_err()
                .to_string()
                .contains("timeout")
        );
        assert_eq!(task.memory_pool().reserved(), 0);
    });
}
