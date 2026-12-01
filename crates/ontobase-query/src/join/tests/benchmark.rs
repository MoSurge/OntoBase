use super::*;
use crate::GraphRelation;
use ontobase_segment::{encode_segment, graph::GraphBudget};
use ontobase_storage_local::LocalStorage;
use std::time::Instant;

struct Grants(u32);
#[async_trait]
impl SecurityEvaluator for Grants {
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Ok((0..self.0).collect())
    }
    async fn filter_facts(&self, ctx: &AuthContext, rows: &[FactHandle]) -> Result<RoaringBitmap> {
        Ok((0..)
            .zip(rows)
            .filter_map(|(i, r)| {
                (r.tenant == ctx.snapshot.branch.tenant
                    && r.namespace == ctx.namespace
                    && r.policy_tags.is_subset(&ctx.policy_tags))
                .then_some(i)
            })
            .collect())
    }
}

const HUB: u64 = 0;
const SELECTOR: u64 = 1;
const SMALL: u64 = 2;
const FIRST: u64 = 10;

/// Two mmap segments split the hub and candidates from half of their endpoints.
/// Six witnesses live solely in L0. One hidden and one expired candidate must
/// be rejected identically by both physical directions.
async fn fixture(fanout: usize, candidates: usize) -> (tempfile::TempDir, Arc<GraphRelation>) {
    let dir = tempfile::tempdir().unwrap();
    let db = LocalStorage::open(dir.path(), []).unwrap();
    let branch = db.ensure_main(TenantId(1)).unwrap();
    let nodes = (0..FIRST + fanout as u64)
        .map(|i| (n(i), true))
        .collect::<Vec<_>>();
    let split = nodes.len() / 2;
    let mut edges = [Vec::new(), Vec::new()];
    let mut hot = Vec::new();
    let step = fanout / candidates;
    for i in 0..fanout {
        let subject = FIRST + i as u64;
        let mut incident = vec![edge(4 * subject, subject, 1, HUB, 0, None)];
        if i % step == 0 && i / step < candidates {
            let j = i / step;
            let mut row = edge(
                4 * subject + 1,
                subject,
                2,
                SELECTOR,
                2,
                (j == 1).then_some(3),
            );
            if j == 0 {
                row.handle.policy_tags = Arc::new(PolicyTagSet::from(["secret".into()]));
            }
            if (2..8).contains(&j) {
                row.handle.trust = TrustTier::ExternalUntrusted;
                hot.push(FactChange {
                    kind: ChangeKind::Insert,
                    fact: row,
                });
            } else {
                incident.push(row);
            }
            if j < 8 {
                incident.push(edge(4 * subject + 2, subject, 3, SMALL, 1, Some(12)));
            }
        }
        for row in incident {
            if subject as usize >= split {
                edges[1].push(row.clone());
            }
            edges[0].push(row);
        }
    }
    let mut state = db.read_manifest(&branch, None).await.unwrap();
    let mut ids = Vec::new();
    for (owners, rows) in [(&nodes[..split], &edges[0]), (&nodes[split..], &edges[1])] {
        let data = encode_segment(branch.tenant, owners, rows).unwrap();
        db.import_segment(&data).await.unwrap();
        ids.push(data.id);
    }
    let head = state.commit;
    state.commit = CommitEpoch(head.0 + 1);
    state.segments = ids.into();
    let sealed = db
        .commit_manifest(ManifestDelta {
            expected_head: head,
            next: state,
        })
        .await
        .unwrap();
    db.apply_batch(
        WriteBatch {
            changes: hot,
            properties: vec![],
        },
        WriteOptions {
            branch: branch.clone(),
            expected_head: Some(sealed.commit),
        },
    )
    .await
    .unwrap();
    let manifest = db.read_manifest(&branch, None).await.unwrap();
    let auth = AuthContext {
        snapshot: SnapshotView {
            branch,
            commit: manifest.commit,
            valid_at: Some(TimestampNs(4)),
        },
        principal: "reader".into(),
        namespace: "public".into(),
        policy_tags: PolicyTagSet::new(),
    };
    let graph = GraphRelation::open(
        &db,
        &manifest,
        auth,
        Arc::new(Grants(nodes.len() as u32)),
        GraphBudget {
            max_segments: 4,
            max_nodes: nodes.len() + 10,
            max_edges: fanout * 5,
        },
    )
    .await
    .unwrap();
    (dir, Arc::new(graph))
}
// The metered snapshot is retained only by the trusted acceptance harness.
// After EOF it includes lazy source work as well as eager CSR and L0 reads.
struct Metered {
    graph: Arc<GraphRelation>,
    execution: std::sync::Mutex<Option<JoinContext>>,
}
#[async_trait]
impl Relation for Metered {
    fn estimate(&self, probe: Probe) -> Option<usize> {
        self.graph.estimate(probe)
    }
    async fn scan(&self, probe: Probe, limits: &JoinContext) -> Result<RowStream> {
        self.execution
            .lock()
            .unwrap()
            .get_or_insert_with(|| limits.clone());
        self.graph.scan(probe, limits).await
    }
}
struct BenchPlan {
    operator: FreeJoinExec,
    source: Arc<Metered>,
}
const VISIT_LIMIT: usize = 3_000_000;
impl BenchPlan {
    async fn collect(&self, task: &Arc<TaskContext>) -> (Vec<RecordBatch>, usize) {
        let batches = run(&self.operator, task).await.unwrap();
        let limits = self.source.execution.lock().unwrap().take().unwrap();
        (batches, VISIT_LIMIT - limits.remaining_visits())
    }
}

fn plans(graph: &Arc<GraphRelation>, hub: bool) -> [BenchPlan; 2] {
    let (pred, endpoint) = if hub { (1, HUB) } else { (3, SMALL) };
    let atoms = vec![
        atom(0, Term::Var(0), pred, c(endpoint)),
        atom(1, Term::Var(0), 2, c(SELECTOR)),
    ];
    [false, true].map(|degree_aware| {
        let source = Arc::new(Metered {
            graph: graph.clone(),
            execution: Default::default(),
        });
        let operator = FreeJoinExec::try_new(
            atoms.clone(),
            source.clone(),
            JoinOptions {
                degree_aware,
                max_bytes: 512 << 20,
                max_visits: VISIT_LIMIT,
                timeout: Duration::from_secs(120),
                ..Default::default()
            },
        )
        .unwrap();
        BenchPlan { operator, source }
    })
}
async fn verify(plans: &[BenchPlan; 2], task: &Arc<TaskContext>, expected: usize) -> [usize; 2] {
    let (control, before) = plans[0].collect(task).await;
    let baseline = answers(&control);
    assert_eq!(baseline.len(), expected);
    assert!(baseline.iter().all(|row| row.start == 2));
    let var = |row: &Answer| row.vars[&0];
    let visible_subjects: std::collections::BTreeSet<_> = baseline.iter().map(var).collect();
    assert!(!visible_subjects.contains(&EncodedValue::node(n(FIRST))));
    assert_eq!(visible_subjects.len(), expected);
    for row in &baseline {
        let subject = EntityId::from_be_bytes(var(row).as_bytes().try_into().unwrap())
            .unwrap()
            .sequence();
        let candidate_fact = FactId::new(1, 4 * subject + 1).unwrap();
        assert_eq!(
            row.evidence[&1],
            (u64::from_be_bytes(candidate_fact.to_be_bytes()), 0)
        );
    }
    assert_eq!(
        baseline
            .iter()
            .filter(|r| r.trust == TrustTier::ExternalUntrusted as u8)
            .count(),
        6
    );
    let (flipped, after) = plans[1].collect(task).await;
    assert_eq!(baseline, answers(&flipped));
    [before, after]
}
#[test]
fn cross_segment_and_hot_hub_join_preserves_authorized_temporal_evidence() {
    runtime().block_on(async {
        let (_dir, graph) = fixture(512, 16).await;
        let plans = plans(&graph, true);
        let visits = verify(&plans, &Arc::new(TaskContext::default()), 14).await;
        assert!(visits[1] * 4 < visits[0]);
    });
}

struct Measurement {
    query_p95_ms: f64,
    block_p95_ms_per_query: f64,
    visits: usize,
}

async fn measure(
    plans: &[BenchPlan; 2],
    task: &Arc<TaskContext>,
    rows: usize,
    pairs: usize,
    queries_per_block: usize,
    label: &str,
) -> [Measurement; 2] {
    let visits = verify(plans, task, rows).await;
    let mut queries: [Vec<f64>; 2] =
        std::array::from_fn(|_| Vec::with_capacity(pairs * queries_per_block));
    let mut blocks: [Vec<f64>; 2] = std::array::from_fn(|_| Vec::with_capacity(pairs));
    for i in 0..pairs {
        // Alternate complete A/B and B/A blocks. Each path runs on the same
        // pinned snapshot. No cooldown or unpaired block is discarded.
        for j in [i % 2, 1 - i % 2] {
            let block_start = Instant::now();
            for _ in 0..queries_per_block {
                let t = Instant::now();
                let (result, actual_visits) = plans[j].collect(task).await;
                queries[j].push(t.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(actual_visits, visits[j]);
                assert_eq!(
                    result.iter().map(RecordBatch::num_rows).sum::<usize>(),
                    rows
                );
            }
            blocks[j].push(block_start.elapsed().as_secs_f64() * 1000.0);
        }
    }
    std::array::from_fn(|j| {
        let queries = &mut queries[j];
        let blocks = &mut blocks[j];
        queries.sort_by(f64::total_cmp);
        blocks.sort_by(f64::total_cmp);
        let percentile =
            |sorted: &[f64], percent: usize| sorted[(sorted.len() * percent).div_ceil(100) - 1];
        let query_p95_ms = percentile(queries, 95);
        let block_p95_ms = percentile(blocks, 95);
        let block_p95_ms_per_query = block_p95_ms / queries_per_block as f64;
        println!(
            "{label} degree_aware={} AB/BA_pairs={pairs} queries/block={queries_per_block} total_queries={} visits/query={} output_rows={rows} query_p50_ms={:.4} query_p95_ms={query_p95_ms:.4} block_min_ms={:.4} block_p50_ms={:.4} block_p95_ms={block_p95_ms:.4} block_p95_ms/query={block_p95_ms_per_query:.4}",
            j == 1,
            queries.len(),
            visits[j],
            percentile(queries, 50),
            blocks[0],
            percentile(blocks, 50)
        );
        Measurement {
            query_p95_ms,
            block_p95_ms_per_query,
            visits: visits[j],
        }
    })
}

#[test]
#[ignore = "100k-edge mmap FreeJoinExec performance acceptance, use --release"]
fn supernode_flip_100k() {
    runtime().block_on(async {
        let (_dir, graph) = fixture(100_000, 100).await;
        let task = Arc::new(TaskContext::default());
        println!(concat!(
            "source=GraphRelation two OSEG mmap segments + L0; ",
            "fanout=100000 candidates=100 six hot witnesses; E pinned; ",
            "valid_at=4; secret + expired removed"
        ));
        let hub = measure(&plans(&graph, true), &task, 98, 16, 1, "hub").await;
        assert!(
            hub[1].visits * 10 <= hub[0].visits,
            "edge visits must drop at least 90%"
        );
        assert!(hub[1].query_p95_ms * 2.0 <= hub[0].query_p95_ms, "hub P95 speedup must reach 2x");
        let small = measure(&plans(&graph, false), &task, 6, 64, 128, "low-degree").await;
        let query_ratio = small[1].query_p95_ms / small[0].query_p95_ms;
        let block_ratio = small[1].block_p95_ms_per_query / small[0].block_p95_ms_per_query;
        println!(
            "hub_query_p95_speedup={:.3}x low_degree_query_p95_ratio={query_ratio:.4} low_degree_block_p95_ratio={block_ratio:.4}",
            hub[0].query_p95_ms / hub[1].query_p95_ms
        );
        assert!(query_ratio <= 1.10, "low-degree single-query P95 regression exceeds 10%");
        assert!(block_ratio <= 1.10, "low-degree amortized block P95 regression exceeds 10%");
    });
}
