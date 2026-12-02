mod common;

use common::TestDir;
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_segment::{
    Direction,
    graph::{GraphBudget, SnapshotGraph},
    search::SnapshotSearch,
    vector::SearchBudget,
};
use ontobase_storage_local::{LocalStorage, compaction::CompactionOptions};
use ontobase_traits::*;
use std::{
    collections::BTreeMap,
    sync::{Arc, Barrier, mpsc},
    thread,
    time::Instant,
};

const TENANT: TenantId = TenantId(17);
const MODEL: u32 = 1234;
const GRAPH: PredId = PredId::new(41);
const VEC: PredId = PredId::new(42);
const TEXT: PredId = PredId::new(43);
const WRITERS: usize = 4;
const READERS: usize = 2;
const SLOTS: usize = 64;
const N: usize = WRITERS * SLOTS;
const BATCH: usize = 50;
const WINDOW: usize = BATCH * 16;
const GRAPH_BUDGET: GraphBudget = GraphBudget {
    max_segments: 8,
    max_nodes: 100_000,
    max_edges: 200_000,
};

fn node(i: usize) -> NodeId {
    NodeId::Entity(EntityId::new(TENANT.0, i as u64).unwrap())
}
fn text_value(rev: u32) -> &'static str {
    if (rev ^ (rev >> 7)).count_ones().is_multiple_of(2) {
        "copper"
    } else {
        "silver"
    }
}
fn vector_value(rev: u32, slot: usize) -> [f32; 4] {
    [rev as f32, slot as f32, 2., 3.]
}
fn fact(slot: usize, rev: u32, predicate: PredId) -> FactRecord {
    FactRecord {
        handle: FactHandle {
            tenant: TENANT,
            id: FactId::new(TENANT.0, u64::from(rev)).unwrap(),
            kind: FactKind::Stated,
            trust: TrustTier::ExternalUntrusted,
            namespace: "passages".into(),
            policy_tags: if slot.is_multiple_of(7) {
                Arc::new(PolicyTagSet::from(["staff".into()]))
            } else {
                Arc::default()
            },
        },
        subject: node(slot + 1),
        predicate,
        object: EncodedValue::node(node(0)),
        valid: ValidInterval::new(TimestampNs(-1), None).unwrap(),
        confidence: Confidence::from_bits(0x3c00).unwrap(),
        props_ref: None,
    }
}

struct Policy;
#[async_trait]
impl SecurityEvaluator for Policy {
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Ok((0..=N as u32).collect())
    }
    async fn filter_facts(
        &self,
        ctx: &AuthContext,
        candidates: &[FactHandle],
    ) -> Result<RoaringBitmap> {
        Ok(candidates
            .iter()
            .zip(0..)
            .filter_map(|(f, i)| {
                (f.tenant == ctx.snapshot.branch.tenant
                    && f.namespace == ctx.namespace
                    && f.policy_tags.is_subset(&ctx.policy_tags))
                .then_some(i)
            })
            .collect())
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Row {
    alive: bool,
    edge: Option<u32>,
    text: Option<u32>,
    vector: Option<u32>,
}

#[derive(Clone, Copy)]
enum Edit {
    Insert,
    Delete,
    Text,
    Vector,
    Revive,
}
#[derive(Clone, Copy)]
struct Event {
    slot: usize,
    rev: u32,
    edit: Edit,
}

impl Event {
    fn stress(lane: usize, step: usize, offset: usize) -> Self {
        let slot = lane * SLOTS + (step * 13 + offset) % SLOTS;
        let rev = (1_000 + step * WRITERS + lane) as u32;
        let edit = if (slot + step / SLOTS).is_multiple_of(2) {
            Edit::Delete
        } else {
            Edit::Insert
        };
        Self { slot, rev, edit }
    }
    fn text(self) -> FieldChange {
        FieldChange {
            fact: fact(self.slot, self.rev, TEXT),
            model_id: MODEL,
            format: FieldFormat::Text,
            value: Some(FieldValue::Text(text_value(self.rev).into())),
        }
    }
    fn vector(self) -> FieldChange {
        FieldChange {
            fact: fact(self.slot, self.rev, VEC),
            model_id: MODEL,
            format: FieldFormat::Dense {
                dim: 4,
                bit_width: 3,
                metric: VectorMetric::SquaredL2,
            },
            value: Some(FieldValue::Dense(Arc::from(vector_value(
                self.rev, self.slot,
            )))),
        }
    }
}

async fn submit(db: &LocalStorage, branch: &BranchName, events: &[Event]) -> CommitEpoch {
    let mut graph = WriteBatch::default();
    let mut media = MediaBatch::default();
    for &e in events {
        let owner = node(e.slot + 1);
        match e.edit {
            Edit::Insert => {
                graph.changes.push(FactChange {
                    kind: ChangeKind::Insert,
                    fact: fact(e.slot, e.rev, GRAPH),
                });
                media.nodes.push((owner, true));
                media.fields.extend([e.text(), e.vector()]);
            }
            Edit::Delete => {
                graph.changes.push(FactChange {
                    kind: ChangeKind::Retract,
                    fact: fact(e.slot, e.rev, GRAPH),
                });
                // Retain the search fields: the node tombstone alone must
                // suppress their sealed postings and any newer L0 version.
                media.nodes.push((owner, false));
            }
            Edit::Text => media.fields.push(e.text()),
            Edit::Vector => media.fields.push(e.vector()),
            Edit::Revive => media.nodes.push((owner, true)),
        }
    }
    let options = WriteOptions {
        branch: branch.clone(),
        expected_head: None,
    };
    for attempt in 0..16 {
        match db
            .apply_multimodal(graph.clone(), media.clone(), options.clone())
            .await
        {
            Ok(commit) => return commit,
            Err(Error::Conflict { .. }) if attempt < 15 => thread::yield_now(),
            Err(e) => panic!("multimodal writer failed on attempt {attempt}: {e}"),
        }
    }
    unreachable!()
}

fn advance(reference: &mut [Row], events: &[Event]) {
    for e in events {
        let row = &mut reference[e.slot];
        match e.edit {
            Edit::Insert => {
                *row = Row {
                    alive: true,
                    edge: Some(e.rev),
                    text: Some(e.rev),
                    vector: Some(e.rev),
                }
            }
            Edit::Delete => {
                row.alive = false;
                row.edge = None;
            }
            Edit::Text => row.text = Some(e.rev),
            Edit::Vector => row.vector = Some(e.rev),
            Edit::Revive => row.alive = true,
        }
    }
}

/// Exhaust every candidate for this pinned epoch. The oracle is driven by
/// committed workload events only and never reads SPO, OSEG or a journal.
async fn verify(
    db: &LocalStorage,
    branch: &BranchName,
    commit: CommitEpoch,
    reference: &[Row],
    staff: bool,
) {
    let view = SnapshotView {
        branch: branch.clone(),
        commit,
        valid_at: Some(TimestampNs(0)),
    };
    let ctx = AuthContext {
        snapshot: view.clone(),
        principal: "fixture".into(),
        namespace: "passages".into(),
        policy_tags: if staff {
            ["staff".into()].into()
        } else {
            PolicyTagSet::new()
        },
    };
    let graph = SnapshotGraph::open(db, db, view, GRAPH_BUDGET)
        .await
        .unwrap();
    let index = SnapshotSearch::open(db, db, &Policy, &ctx, GRAPH_BUDGET)
        .await
        .unwrap();
    let visible = reference
        .iter()
        .enumerate()
        .filter(|(slot, row)| row.alive && (staff || !slot.is_multiple_of(7)));
    let pair = |slot: usize, rev: u32| {
        (
            node(slot + 1),
            FactId::new(TENANT.0, u64::from(rev)).unwrap(),
        )
    };
    let id = |f: &FactRecord| {
        assert_eq!(f.handle.trust, TrustTier::ExternalUntrusted);
        (f.subject, f.handle.id)
    };

    let mut actual = graph
        .authorized_neighbors(node(0), Direction::In, &ctx, &Policy)
        .await
        .unwrap()
        .iter()
        .map(id)
        .collect::<Vec<_>>();
    actual.sort_unstable();
    let expected = visible
        .clone()
        .filter_map(|(slot, row)| row.edge.map(|r| pair(slot, r)))
        .collect::<Vec<_>>();
    assert_eq!(actual, expected, "graph at {commit:?} staff={staff}");

    // Change the query at every epoch. Check exact distances and ranking in
    // addition to revision witnesses, detecting stale raw vectors under a new ID.
    let q = (commit.0 % 173) as f32;
    let query = [q, 17., 2., 3.];
    let mut expected = visible
        .clone()
        .filter_map(|(slot, row)| {
            row.vector.map(|r| {
                let dx = f64::from(r) - f64::from(q);
                let dy = slot as f64 - 17.;
                (dx * dx + dy * dy, pair(slot, r))
            })
        })
        .collect::<Vec<_>>();
    expected.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    for k in [1, N] {
        let actual = index
            .vectors(VEC, MODEL, &query, k, SearchBudget::default())
            .unwrap()
            .into_iter()
            .map(|h| (h.score, id(&h.fact)))
            .collect::<Vec<_>>();
        assert_eq!(
            actual,
            &expected[..k.min(expected.len())],
            "vectors at {commit:?} staff={staff} k={k}"
        );
    }

    for term in ["copper", "silver"] {
        let expected = visible
            .clone()
            .filter_map(|(slot, row)| {
                row.text
                    .filter(|&r| text_value(r) == term)
                    .map(|r| pair(slot, r))
            })
            .collect::<Vec<_>>();
        for k in [1, N] {
            let mut actual = index
                .text(TEXT, MODEL, term, k)
                .unwrap()
                .into_iter()
                .map(|h| {
                    assert!(h.score.is_finite() && h.score > 0.0);
                    id(&h.fact)
                })
                .collect::<Vec<_>>();
            actual.sort_unstable();
            // Every matching document has one token with the same frequency,
            // so global BM25 ties are resolved by ascending subject ID.
            assert_eq!(
                actual,
                &expected[..k.min(expected.len())],
                "text {term} at {commit:?} staff={staff} k={k}"
            );
        }
    }
}

type Check = (CommitEpoch, Vec<Row>);

/// Within a window writers serialize only on the real storage writer. The
/// coordinator orders their receipts and sends a copy of the corresponding
/// reference state to an independent pair of readers.
fn window(
    db: &LocalStorage,
    branch: &BranchName,
    reference: &mut [Row],
    base: CommitEpoch,
    start: usize,
    end: usize,
    offset: usize,
) -> usize {
    thread::scope(|scope| {
        let (tx, rx) = mpsc::sync_channel(WRITERS);
        let gate = Arc::new(Barrier::new(WRITERS));
        for lane in 0..WRITERS {
            let (tx, gate) = (tx.clone(), gate.clone());
            scope.spawn(move || {
                gate.wait();
                for n in (start..end).step_by(BATCH) {
                    let events = (n..(n + BATCH).min(end))
                        .map(|step| Event::stress(lane, step, offset))
                        .collect::<Vec<_>>();
                    let epoch = block_on(submit(db, branch, &events));
                    tx.send((epoch, events)).unwrap();
                }
            });
        }
        drop(tx);
        let trace = std::env::var_os("ONTOBASE_BENCH_SEED").is_some();
        let readers = (0..READERS)
            .map(|_| {
                let (tx, rx) = mpsc::sync_channel::<Check>(1);
                scope.spawn(move || {
                    for (epoch, rows) in rx {
                        block_on(verify(db, branch, epoch, &rows, epoch.0.is_multiple_of(2)));
                        if trace {
                            eprintln!(
                                "snapshot_case epoch={} node_states={} mismatches=0 ghosts=0",
                                epoch.0,
                                rows.len()
                            );
                        }
                    }
                });
                tx
            })
            .collect::<Vec<_>>();
        let mut waiting = BTreeMap::new();
        let mut checked = 0usize;
        for (epoch, events) in rx {
            assert!(waiting.insert(epoch, events).is_none());
            while let Some(events) = waiting.remove(&CommitEpoch(base.0 + checked as u64 + 1)) {
                // Each counted event actually changes node membership.
                for e in &events {
                    assert_ne!(reference[e.slot].alive, matches!(e.edit, Edit::Insert));
                }
                advance(reference, &events);
                let epoch = CommitEpoch(base.0 + checked as u64 + 1);
                readers[checked % READERS]
                    .send((epoch, reference.to_vec()))
                    .unwrap();
                checked += 1;
            }
        }
        assert!(waiting.is_empty());
        assert_eq!(checked, WRITERS * (end - start).div_ceil(BATCH));
        checked
    })
}

fn run(n: usize) {
    let offset = std::env::var("ONTOBASE_BENCH_SEED")
        .ok()
        .map(|s| (s.parse::<u64>().unwrap() % SLOTS as u64) as usize)
        .unwrap_or(0);
    let t = Instant::now();
    let dir = TestDir::new();
    let db = LocalStorage::open(&dir.path, []).unwrap();
    let branch = db.ensure_main(TENANT).unwrap();
    let mut reference = vec![Row::default(); N];
    let seed = (0..N)
        .step_by(2)
        .map(|slot| Event {
            slot,
            rev: slot as u32 + 1,
            edit: Edit::Insert,
        })
        .collect::<Vec<_>>();
    let seed_epoch = block_on(submit(&db, &branch, &seed));
    advance(&mut reference, &seed);
    let initial = reference.clone();
    let mut base = block_on(db.compact(&branch, CompactionOptions::default()))
        .unwrap()
        .snapshot
        .commit;
    let mut commits = 0;
    let mut publications = 1;
    let mut last_data = seed_epoch;
    for start in (0..n / WRITERS).step_by(WINDOW) {
        let end = (start + WINDOW).min(n / WRITERS);
        let checked = window(&db, &branch, &mut reference, base, start, end, offset);
        commits += checked;
        last_data = CommitEpoch(base.0 + checked as u64);
        base = block_on(db.compact(&branch, CompactionOptions::default()))
            .unwrap()
            .snapshot
            .commit;
        block_on(verify(&db, &branch, base, &reference, true));
        publications += 1;
        eprintln!(
            "mutations={} receipts={} sealed={base:?} elapsed={:?}",
            end * WRITERS,
            commits,
            t.elapsed()
        );
    }
    drop(db);
    let db = LocalStorage::open(&dir.path, []).unwrap();
    block_on(verify(&db, &branch, seed_epoch, &initial, false));
    block_on(verify(&db, &branch, last_data, &reference, false));
    block_on(verify(&db, &branch, base, &reference, true));
    let inserts = (0..n / WRITERS)
        .flat_map(|step| (0..WRITERS).map(move |lane| Event::stress(lane, step, offset)))
        .filter(|e| matches!(e.edit, Edit::Insert))
        .count();
    eprintln!(
        "mutations={n} inserts={inserts} deletes={} writers={WRITERS} readers={READERS} writer_snapshots={commits} publications={publications} logical_nodes={N} exhaustive_node_states={} mismatches=0 ghosts=0 elapsed={:?}",
        n - inserts,
        commits * N,
        t.elapsed()
    );
}

#[test]
fn ten_thousand_concurrent_multimodal_mutations() {
    run(10_000);
}
#[test]
#[ignore = "100k local release acceptance"]
fn hundred_thousand_concurrent_multimodal_mutations() {
    run(100_000);
}

#[test]
fn independent_field_replacement_deletion_revival_and_permissions() {
    block_on(async {
        let dir = TestDir::new();
        let db = LocalStorage::open(&dir.path, []).unwrap();
        let branch = db.ensure_main(TENANT).unwrap();
        let mut rows = vec![Row::default(); N];
        let events = [
            Event {
                slot: 0,
                rev: 1,
                edit: Edit::Insert,
            },
            Event {
                slot: 1,
                rev: 2,
                edit: Edit::Insert,
            },
        ];
        submit(&db, &branch, &events).await;
        advance(&mut rows, &events);
        let sealed = db
            .compact(&branch, CompactionOptions::default())
            .await
            .unwrap()
            .snapshot;
        let initial = rows.clone();
        for (i, edit) in [
            Edit::Text,
            Edit::Vector,
            Edit::Delete,
            Edit::Text,
            Edit::Revive,
        ]
        .into_iter()
        .enumerate()
        {
            let edits = [
                Event {
                    slot: 0,
                    rev: 100 + i as u32,
                    edit,
                },
                Event {
                    slot: 1,
                    rev: 500 + i as u32,
                    edit,
                },
            ];
            let head = submit(&db, &branch, &edits).await;
            advance(&mut rows, &edits);
            verify(&db, &branch, head, &rows, false).await;
            verify(&db, &branch, head, &rows, true).await;
        }
        let published = db
            .compact(&branch, CompactionOptions::default())
            .await
            .unwrap()
            .snapshot;
        drop(db);
        let db = LocalStorage::open(&dir.path, []).unwrap();
        verify(&db, &branch, sealed.commit, &initial, true).await;
        verify(&db, &branch, published.commit, &rows, true).await;
    });
}
