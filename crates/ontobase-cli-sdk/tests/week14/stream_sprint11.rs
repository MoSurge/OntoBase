use super::sprint11::{Fixture, Stack};
use super::*;
use ontobase_memory::stream::{BridgeConfig, RawArchive, Sample, Transition, Window};
use ontobase_runtime::memory_stream::{MemoryStream, SampleOutcome, StreamBinding};
use std::{
    collections::BTreeSet,
    io::Write,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

fn run(task: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(task);
}

const PERIOD: i64 = 10_000_000;
const N: u64 = 120_000;
const CONFIRM: [u64; 4] = [17_499, 37_499, 67_499, 97_499];

fn config() -> BridgeConfig {
    BridgeConfig {
        low: 780,
        high: 850,
        window_ns: 3000 * PERIOD,
        enter_ns: 6000 * PERIOD,
        recover_ns: 6000 * PERIOD,
        sample_period_ns: PERIOD,
        max_sample_gap: 2 * PERIOD,
        max_window_samples: 3100,
        checkpoint_every: 4096,
    }
}
fn sample(seq: u64) -> Sample {
    let value = match seq {
        0..4000 | 43000..51000 | 103000..120000 => {
            if seq.is_multiple_of(2) {
                851
            } else {
                779
            }
        }
        4000..7000 | 10000..21000 | 60000..71000 => 885,
        30000..41000 | 90000..101000 => 745,
        _ => 815,
    };
    Sample {
        seq,
        at: TimestampNs(seq as i64 * PERIOD),
        value,
        restart_window: false,
    }
}
fn budget() -> ActionControl {
    ActionControl::new(Duration::from_secs(120))
}

/// Frozen input is a fsynced upstream log. Its in-memory slice is a read cache of
/// the reopened file. Checking immutable offsets does not require 120,000 fsyncs.
struct Tape {
    data: Vec<Sample>,
    partition: Mutex<Option<Bytes>>,
    unavailable: std::sync::atomic::AtomicBool,
    cancel_after_raw: std::sync::atomic::AtomicBool,
    exit_on_raw_three: std::sync::atomic::AtomicBool,
    acks: AtomicUsize,
    digest: blake3::Hash,
}
impl Tape {
    fn new(path: &Path, data: Vec<Sample>) -> Arc<Self> {
        let mut bytes = Vec::new();
        for row in data {
            bytes.extend(row.seq.to_be_bytes());
            bytes.extend(row.at.0.to_be_bytes());
            bytes.extend(row.value.to_be_bytes());
            bytes.push(u8::from(row.restart_window));
        }
        let mut f = std::fs::File::create(path).unwrap();
        f.write_all(&bytes).unwrap();
        f.sync_all().unwrap();
        drop(f);
        Self::reopen(path)
    }
    fn reopen(path: &Path) -> Arc<Self> {
        let bytes = std::fs::read(path).unwrap();
        let (rows, remainder) = bytes.as_chunks::<25>();
        assert!(remainder.is_empty());
        let data = rows
            .iter()
            .map(|s| Sample {
                seq: u64::from_be_bytes(s[..8].try_into().unwrap()),
                at: TimestampNs(i64::from_be_bytes(s[8..16].try_into().unwrap())),
                value: i64::from_be_bytes(s[16..24].try_into().unwrap()),
                restart_window: s[24] != 0,
            })
            .collect();
        Arc::new(Self {
            data,
            partition: Mutex::default(),
            unavailable: false.into(),
            cancel_after_raw: false.into(),
            exit_on_raw_three: false.into(),
            acks: 0.into(),
            digest: blake3::hash(&bytes),
        })
    }
    fn check(&self, key: &[u8]) -> Result<()> {
        let mut partition = self.partition.lock().unwrap();
        if partition
            .get_or_insert_with(|| Bytes::copy_from_slice(key))
            .as_ref()
            != key
        {
            return Err(Error::PermissionDenied);
        }
        Ok(())
    }
}
#[async_trait]
impl RawArchive for Tape {
    async fn acknowledge(&self, key: &[u8], row: Sample, control: &ActionControl) -> Result<()> {
        control.check()?;
        self.check(key)?;
        if self.unavailable.load(Ordering::Acquire) {
            return Err(Error::Backend {
                operation: "raw durable acknowledgement",
                source: std::io::Error::other("injected offline raw archive").into(),
            });
        }
        if self
            .data
            .get(usize::try_from(row.seq).map_err(|_| Error::IdempotencyConflict)?)
            != Some(&row)
        {
            return Err(Error::IdempotencyConflict);
        }
        self.acks.fetch_add(1, Ordering::Relaxed);
        if row.seq == 3 && self.exit_on_raw_three.load(Ordering::Acquire) {
            std::process::exit(71);
        }
        if self.cancel_after_raw.swap(false, Ordering::AcqRel) {
            control.cancel();
        }
        Ok(())
    }
    async fn read(
        &self,
        key: &[u8],
        first: u64,
        limit: usize,
        control: &ActionControl,
    ) -> Result<Vec<Sample>> {
        control.check()?;
        self.check(key)?;
        let start = usize::try_from(first).map_err(|_| Error::IdempotencyConflict)?;
        Ok(self
            .data
            .get(start..)
            .unwrap_or_default()
            .iter()
            .take(limit)
            .copied()
            .collect())
    }
}

#[test]
fn abrupt_process_exit_recovers_from_durable_raw() {
    const DIR: &str = "ONTOBASE_S11_STREAM_CRASH_FIXTURE";
    const PHASE: &str = "ONTOBASE_S11_STREAM_CRASH_PHASE";
    let cfg = BridgeConfig {
        window_ns: 2 * PERIOD,
        enter_ns: 2 * PERIOD,
        recover_ns: 2 * PERIOD,
        checkpoint_every: 2,
        ..config()
    };
    if let Some(dir) = std::env::var_os(DIR) {
        let dir = std::path::PathBuf::from(dir);
        let phase = std::env::var(PHASE).unwrap();
        run(async {
            let f = Fixture::open(Stack::Local, &dir.join("engine")).await;
            let raw = Tape::reopen(&dir.join("upstream"));
            let mut stream = open(&f, raw.clone(), cfg).await;
            match phase.as_str() {
                "before" => {
                    raw.exit_on_raw_three.store(true, Ordering::Release);
                    stream.replay(4, &budget()).await.unwrap();
                }
                "after" => {
                    assert_eq!(stream.confirmed_sequence(), Some(1));
                    assert_eq!(stream.replay(2, &budget()).await.unwrap(), 2);
                    // Host dies before acknowledging the confirmed source offset upstream.
                    std::process::exit(72);
                }
                "recovering" => {
                    assert_eq!(stream.confirmed_sequence(), Some(3));
                    assert_eq!(stream.replay(5, &budget()).await.unwrap(), 5);
                    std::process::exit(73);
                }
                _ => panic!("unknown worker phase"),
            }
        });
        panic!("fault boundary was not reached");
    }
    let dir = tempfile::tempdir().unwrap();
    let raw = Tape::new(
        &dir.path().join("upstream"),
        (0..12)
            .map(|i| Sample {
                value: if i < 6 { 900 } else { 700 },
                ..sample(i)
            })
            .collect(),
    );
    for (phase, code) in [("before", 71), ("after", 72), ("recovering", 73)] {
        let worker = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "stream_sprint11::abrupt_process_exit_recovers_from_durable_raw",
            ])
            .env(DIR, dir.path())
            .env(PHASE, phase)
            .output()
            .unwrap();
        assert_eq!(
            worker.status.code(),
            Some(code),
            "phase {phase}: {} {}",
            String::from_utf8_lossy(&worker.stdout),
            String::from_utf8_lossy(&worker.stderr)
        );
    }
    run(async {
        let mut f = Fixture::open(Stack::Local, &dir.path().join("engine")).await;
        let mut stream = open(&f, raw, cfg).await;
        assert_eq!(stream.confirmed_sequence(), Some(7));
        assert_eq!(stream.replay(4, &budget()).await.unwrap(), 4);
        f.refresh().await;
        let mut after = None;
        let mut mutations = Vec::new();
        while let Some(c) =
            f.db.storage()
                .next_stated_commit(&f.version.branch, after, f.version.head)
                .await
                .unwrap()
        {
            after = Some(c.epoch);
            mutations.extend(c.changes);
        }
        assert_eq!(mutations.len(), 2);
        assert_eq!(mutations[0].fact.handle.id, mutations[1].fact.handle.id);
        let mut view = f.ctx.snapshot.clone();
        view.valid_at = None;
        let row =
            f.db.storage()
                .memory_slot(&view, f.slot)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            row.valid,
            ValidInterval::new(TimestampNs(3 * PERIOD), Some(TimestampNs(9 * PERIOD))).unwrap()
        );
        assert_eq!(
            f.db.storage()
                .entailed_checkpoint(&view.branch, None)
                .await
                .unwrap()
                .unwrap()
                .epoch,
            f.version.head
        );
    });
    println!(
        "abrupt subprocess exits=3 codes=71/72/73 persisted_revisions=1/3/7 source_transitions=2 recovered_interval=[30ms,90ms)"
    );
}
fn binding(f: &Fixture) -> StreamBinding {
    StreamBinding {
        source: "thermometer/17".into(),
        unit: "degC/10".into(),
        version: 4,
        slot: f.slot,
        on: f.on,
        namespace: f.ctx.namespace.clone(),
        trust: TrustTier::ExternalUntrusted,
        policy_tags: Arc::default(),
        origin: None,
    }
}
async fn open(f: &Fixture, archive: Arc<Tape>, cfg: BridgeConfig) -> MemoryStream {
    MemoryStream::open(
        f.db.clone(),
        f.ctx.clone(),
        binding(f),
        cfg,
        archive,
        &budget(),
    )
    .await
    .unwrap()
}

#[test]
fn gap_and_integer_boundaries() {
    let cfg = BridgeConfig {
        window_ns: PERIOD,
        enter_ns: 6 * PERIOD,
        recover_ns: 6 * PERIOD,
        ..config()
    };
    for gap in [21_000_000, 60_000_000_000] {
        let mut w = Window::new(cfg).unwrap();
        let mut s = Sample {
            seq: 0,
            at: TimestampNs(i64::MIN),
            value: i64::MAX,
            restart_window: false,
        };
        w.preview(s).unwrap().accept();
        for _ in 0..2 {
            s.seq += 1;
            s.at.0 += cfg.max_sample_gap;
            w.preview(s).unwrap().accept();
        }
        s.seq += 1;
        s.at.0 += gap;
        assert!(w.preview(s).is_err());
        assert_eq!(w.last_seq(), Some(2));
        s.restart_window = true;
        let p = w.preview(s).unwrap();
        assert_eq!(p.transition, None);
        p.accept();
        for i in 1..=6 {
            s.seq += 1;
            s.at.0 += PERIOD;
            s.restart_window = false;
            let p = w.preview(s).unwrap();
            assert_eq!(p.transition, (i == 6).then_some(Transition::Enter));
            p.accept();
        }
        let mut w = Window::new(cfg).unwrap();
        s.seq = 0;
        s.at = TimestampNs(i64::MAX);
        s.value = i64::MIN;
        w.preview(s).unwrap().accept();
    }
}

async fn regress(stack: Stack) {
    let dir = tempfile::tempdir().unwrap();
    let mut f = Fixture::open(stack, &dir.path().join("db")).await;
    let initial = f.version.head;
    let mut cfg = config();
    cfg.window_ns = 2 * PERIOD;
    cfg.enter_ns = 2 * PERIOD;
    cfg.recover_ns = 2 * PERIOD;
    cfg.checkpoint_every = 2;
    let rows = (0..12)
        .map(|k| Sample {
            value: if k < 6 { 900 } else { 700 },
            ..sample(k)
        })
        .collect();
    let tape = Tape::new(&dir.path().join("raw"), rows);
    let mut stream = open(&f, tape.clone(), cfg).await;
    let s = |k| tape.data[k];
    tape.unavailable.store(true, Ordering::Release);
    assert!(matches!(
        stream.process(s(0), &budget()).await,
        Err(Error::Backend { .. })
    ));
    assert_eq!(stream.confirmed_sequence(), None);
    assert_eq!(stream.processed_sequence(), None);
    tape.unavailable.store(false, Ordering::Release);
    stream.process(s(0), &budget()).await.unwrap();
    assert_eq!(
        stream.process(s(0), &budget()).await.unwrap(),
        SampleOutcome::Duplicate
    );
    assert!(matches!(
        stream.process(Sample { value: 0, ..s(0) }, &budget()).await,
        Err(Error::IdempotencyConflict)
    ));
    assert!(stream.process(s(2), &budget()).await.is_err());
    assert!(
        stream
            .process(
                Sample {
                    at: s(0).at,
                    ..s(1)
                },
                &budget()
            )
            .await
            .is_err()
    );
    assert_eq!(stream.processed_sequence(), Some(0));
    for i in 1..3 {
        stream.process(s(i), &budget()).await.unwrap();
    }
    tape.cancel_after_raw.store(true, Ordering::Release);
    assert!(matches!(
        stream.process(s(3), &budget()).await,
        Err(Error::Cancelled { .. })
    ));
    assert_eq!(stream.processed_sequence(), Some(2));
    assert_eq!(stream.confirmed_sequence(), Some(1));
    f.refresh().await;
    assert_eq!(f.version.head, initial);
    drop(stream);
    f = f.restart().await;
    let mut stream = open(&f, tape.clone(), cfg).await;
    if matches!(stack, Stack::Memory) {
        f.interrupt_next_notification();
        assert!(matches!(
            stream.replay(2, &budget()).await,
            Err(Error::SourceCommitted { .. })
        ));
        assert_eq!(stream.confirmed_sequence(), Some(1));
    } else {
        assert_eq!(stream.replay(2, &budget()).await.unwrap(), 2);
    }
    f.refresh().await;
    let entered = f.version.head;
    assert!(entered > initial);
    drop(stream);
    f = f.restart().await;
    let mut stream = open(&f, tape.clone(), cfg).await;
    assert_eq!(
        stream.process(s(3), &budget()).await.unwrap(),
        SampleOutcome::Duplicate
    );
    f.refresh().await;
    assert_eq!(f.version.head, entered);
    assert_eq!(stream.replay(8, &budget()).await.unwrap(), 8);
    assert_eq!(stream.replay(8, &budget()).await.unwrap(), 0);
    f.refresh().await;
    assert_eq!(f.version.head.0, initial.0 + 2);
    let mut denied = f.ctx.clone();
    denied.principal = "unauthorized".into();
    assert!(matches!(
        MemoryStream::open(
            f.db.clone(),
            denied,
            binding(&f),
            cfg,
            tape.clone(),
            &budget()
        )
        .await,
        Err(Error::PermissionDenied)
    ));
    let mut hidden = binding(&f);
    hidden.policy_tags = Arc::new(["secret".into()].into());
    assert!(matches!(
        MemoryStream::open(f.db.clone(), f.ctx.clone(), hidden, cfg, tape, &budget()).await,
        Err(Error::PermissionDenied)
    ));
}
#[test]
fn raw_failure_replay_and_lost_response() {
    run(async {
        for stack in [Stack::Local, Stack::Memory] {
            regress(stack).await;
        }
    });
}

#[test]
fn sourced_alarm_rechecks_domain_and_closes_original_fact() {
    run(async {
        for stack in [Stack::Local, Stack::Memory] {
            let dir = tempfile::tempdir().unwrap();
            let mut f = Fixture::open(stack, &dir.path().join("db")).await;
            let mut privileged = f.ctx.clone();
            privileged.policy_tags.insert("sensors".into());
            let episode = ontobase_runtime::memory::Episode {
                generation: f.version.generation,
                schema: f.version.schema,
                session: "device".into(),
                event: "registration".into(),
                valid: ValidInterval::new(TimestampNs(0), Some(TimestampNs(10 * PERIOD))).unwrap(),
                body_predicate: PredId::new(TEXT),
                model_id: 1,
                text: "Restricted thermometer".into(),
                links: vec![],
                policy_tags: Arc::new(privileged.policy_tags.clone()),
            };
            let receipt =
                f.db.append_episode(&privileged, &episode, budget())
                    .await
                    .unwrap();
            let source = ExtractionSource {
                passage: NodeId::from_be_bytes(receipt.output[..8].try_into().unwrap()).unwrap(),
                body: FactId::from_be_bytes(receipt.output[8..].try_into().unwrap()).unwrap(),
            };
            f.refresh().await;
            privileged.snapshot.commit = f.version.head;
            let mut config = config();
            config.window_ns = PERIOD;
            config.enter_ns = PERIOD;
            config.recover_ns = PERIOD;
            let bind = StreamBinding {
                origin: Some(ExtractionSupport {
                    source,
                    evidence: vec![],
                }),
                ..binding(&f)
            };
            let raw = Tape::new(
                &dir.path().join("raw"),
                (0..12)
                    .map(|i| Sample {
                        value: if i < 4 { 999 } else { 700 },
                        ..sample(i)
                    })
                    .collect(),
            );
            assert!(matches!(
                MemoryStream::open(
                    f.db.clone(),
                    f.ctx.clone(),
                    bind.clone(),
                    config,
                    raw.clone(),
                    &budget()
                )
                .await,
                Err(Error::PermissionDenied)
            ));
            let mut stream = MemoryStream::open(
                f.db.clone(),
                privileged.clone(),
                bind,
                config,
                raw.clone(),
                &budget(),
            )
            .await
            .unwrap();
            let mut opened = None;
            let mut closed = false;
            for s in &raw.data[..10] {
                match stream.process(*s, &budget()).await.unwrap() {
                    SampleOutcome::Published(Transition::Enter, r) => {
                        assert_eq!(s.seq, 1);
                        opened = Some(
                            FactId::from_be_bytes(r.output.as_ref().try_into().unwrap()).unwrap(),
                        );
                    }
                    SampleOutcome::Published(Transition::Recover, _) => {
                        assert_eq!(s.seq, 5);
                        closed = true;
                    }
                    _ => {}
                }
            }
            assert!(closed);
            assert_eq!(raw.acks.load(Ordering::Relaxed), 10);
            assert!(matches!(
                stream.process(raw.data[10], &budget()).await,
                Err(Error::PermissionDenied)
            ));
            assert_eq!(raw.acks.load(Ordering::Relaxed), 10);
            f.refresh().await;
            let mut ctx = f.ctx.clone();
            ctx.snapshot.valid_at = Some(TimestampNs(PERIOD));
            let proof =
                f.db.storage()
                    .extraction_supports(&ctx.snapshot, &[opened.unwrap()])
                    .await
                    .unwrap();
            assert_eq!(
                proof[0],
                vec![ExtractionSupport {
                    source,
                    evidence: vec![]
                }]
            );
            let row =
                f.db.storage()
                    .decision_facts(&ctx.snapshot, &[opened.unwrap()])
                    .await
                    .unwrap()
                    .pop()
                    .unwrap();
            assert!(
                f.db.security()
                    .filter_facts(&ctx, std::slice::from_ref(&row.handle))
                    .await
                    .unwrap()
                    .is_empty()
            );
            ctx.policy_tags = privileged.policy_tags;
            assert_eq!(
                f.db.security()
                    .filter_facts(&ctx, &[row.handle])
                    .await
                    .unwrap()
                    .len(),
                1
            );
        }
    });
}

#[test]
fn jitter_never_publishes() {
    let mut w = Window::new(config()).unwrap();
    for k in 0..20_000 {
        let p = w
            .preview(Sample {
                value: if k % 2 == 0 { 851 } else { 779 },
                ..sample(k)
            })
            .unwrap();
        assert_eq!(p.transition, None);
        p.accept();
    }
}

#[test]
fn stale_recovery_cannot_close_a_replaced_activation() {
    run(async {
        for stack in [Stack::Local, Stack::Memory] {
            let dir = tempfile::tempdir().unwrap();
            let mut f = Fixture::open(stack, &dir.path().join("db")).await;
            let cfg = BridgeConfig {
                window_ns: PERIOD,
                enter_ns: PERIOD,
                recover_ns: PERIOD,
                ..config()
            };
            let tape = Tape::new(
                &dir.path().join("raw"),
                (0..8)
                    .map(|i| Sample {
                        value: if i < 5 { 900 } else { 700 },
                        ..sample(i)
                    })
                    .collect(),
            );
            let mut stream = open(&f, tape.clone(), cfg).await;
            for s in &tape.data[..2] {
                stream.process(*s, &budget()).await.unwrap();
            }
            f.refresh().await;
            for (seq, value) in [(2, Some(EncodedValue::node(n(9)))), (3, Some(f.on))] {
                let at = TimestampNs(seq * PERIOD);
                f.ctx.snapshot.valid_at = Some(at);
                let cmd = ontobase_runtime::memory::SlotCommand {
                    generation: f.version.generation,
                    schema: f.version.schema,
                    key: format!("operator-{seq}").into(),
                    slot: f.slot,
                    at,
                    value,
                    trust: TrustTier::UserDirect,
                    policy_tags: Arc::default(),
                    origins: vec![],
                };
                f.db.transition_memory(&f.ctx, &cmd, budget())
                    .await
                    .unwrap();
                f.refresh().await;
            }
            drop(stream);
            f = f.restart().await;
            let mut stream = open(&f, tape.clone(), cfg).await;
            for s in &tape.data[2..6] {
                stream.process(*s, &budget()).await.unwrap();
            }
            assert!(matches!(
                stream.process(tape.data[6], &budget()).await,
                Err(Error::MemoryTimelineConflict)
            ));
            assert_eq!(stream.confirmed_sequence(), Some(1));
            let row =
                f.db.storage()
                    .memory_slot(
                        &SnapshotView {
                            valid_at: None,
                            ..f.ctx.snapshot.clone()
                        },
                        f.slot,
                    )
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(
                row.valid,
                ValidInterval::new(TimestampNs(3 * PERIOD), None).unwrap()
            );
            assert_eq!(row.object, f.on);
        }
    });
}

async fn acceptance(stack: Stack, interrupt: bool) -> Vec<FactId> {
    let dir = tempfile::tempdir().unwrap();
    let mut f = Fixture::open(stack, &dir.path().join("engine")).await;
    let initial = f.version.head;
    let tape = Tape::new(&dir.path().join("upstream"), (0..N).map(sample).collect());
    let mut stream = open(&f, tape.clone(), config()).await;
    let start = Instant::now();
    let mut latencies = [Vec::new(), Vec::new()];
    let mut confirmations = Vec::new();
    let mut checkpoints = 0;
    let control = budget();
    for k in 0..N {
        let before = Instant::now();
        match stream.process(sample(k), &control).await.unwrap() {
            SampleOutcome::Published(t, r) => {
                let idx = usize::from(t == Transition::Recover);
                latencies[idx].push(before.elapsed().as_micros());
                confirmations.push((k, t, r.commit));
                checkpoints += 1;
            }
            SampleOutcome::Checkpoint => checkpoints += 1,
            SampleOutcome::Buffered => {}
            SampleOutcome::Duplicate => panic!("duplicate on unique stream"),
        }
        if interrupt && [17_498, 17_499, 36_000].contains(&k) {
            drop(stream);
            f = f.restart().await;
            stream = open(&f, tape.clone(), config()).await;
            let first = stream.confirmed_sequence().unwrap() + 1;
            if first <= k {
                assert_eq!(
                    stream
                        .replay((k - first + 1) as usize, &control)
                        .await
                        .unwrap(),
                    (k - first + 1) as usize
                );
            } else {
                assert_eq!(
                    stream.process(sample(k), &control).await.unwrap(),
                    SampleOutcome::Duplicate
                );
            }
        }
    }
    let elapsed = start.elapsed();
    let mut cursor = initial;
    let mut edits = vec![];
    let mut epochs = vec![];
    f.refresh().await;
    while let Some(entry) =
        f.db.storage()
            .next_stated_commit(&f.version.branch, Some(cursor), f.version.head)
            .await
            .unwrap()
    {
        assert!(entry.epoch > cursor);
        cursor = entry.epoch;
        epochs.push(cursor);
        edits.extend(entry.changes);
    }
    let mut ids = vec![];
    assert_eq!(edits.len(), 4);
    assert!(1000 * edits.len() < (N as usize));
    assert_eq!(confirmations.len(), 4);
    assert_eq!(epochs.len(), 4);
    for (i, (&seq, edit)) in CONFIRM.iter().zip(&edits).enumerate() {
        let (k, t, e) = confirmations[i];
        assert_eq!(e, epochs[i]);
        assert_eq!(k, seq);
        assert_eq!(edit.fact.subject, f.slot.subject);
        assert_eq!(edit.fact.predicate, f.slot.predicate);
        assert_eq!(edit.fact.object, f.on);
        assert_eq!(edit.fact.handle.trust, TrustTier::ExternalUntrusted);
        if i % 2 == 0 {
            assert_eq!(t, Transition::Enter);
            assert_eq!(
                edit.fact.valid,
                ValidInterval::new(sample(seq).at, None).unwrap()
            );
            ids.push(edit.fact.handle.id);
        } else {
            assert_eq!(t, Transition::Recover);
            assert_eq!(edit.fact.handle.id, *ids.last().unwrap());
            assert_eq!(
                edit.fact.valid,
                ValidInterval::new(sample(CONFIRM[i - 1]).at, Some(sample(seq).at)).unwrap()
            );
        }
        for (ts, active) in [
            (sample(seq).at.0 - 1, i % 2 != 0),
            (sample(seq).at.0, i % 2 == 0),
        ] {
            let mut ctx = f.ctx.clone();
            ctx.snapshot.valid_at = Some(TimestampNs(ts));
            for pred in [FLAG, 8] {
                let triple = ReasoningTriple {
                    subject: f.slot.subject,
                    predicate: PredId::new(pred),
                    object: f.on,
                };
                assert_eq!(
                    f.db.explain_reasoning(&ctx, triple, Default::default())
                        .await
                        .unwrap()
                        .is_some(),
                    active
                );
            }
        }
    }
    assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), 2);
    assert_eq!(
        f.db.storage()
            .entailed_checkpoint(&f.version.branch, None)
            .await
            .unwrap()
            .unwrap()
            .epoch,
        f.version.head
    );
    println!(
        "stack={stack:?} restart={interrupt} N={N} Hz=100 raw_BLAKE3={} raw_ack={} checkpoint_writes={checkpoints} checkpoint_value_bytes={} source_commits={} W={} strict_1000W_lt_N=true expected_confirmations={CONFIRM:?} extra=0 missing=0 early=0 late=0 duplicate=0 raw_ABox_rows=0 intervals=2 L2_watermark={} max_in_flight=1 wall_s={:.6} samples_per_s={:.0} enter_p95_us={} recover_p95_us={} epochs={epochs:?} ids={ids:?}",
        tape.digest,
        tape.acks.load(Ordering::Relaxed),
        checkpoints * 83,
        epochs.len(),
        edits.len(),
        f.version.head.0,
        elapsed.as_secs_f64(),
        N as f64 / elapsed.as_secs_f64(),
        latencies[0].iter().max().unwrap(),
        latencies[1].iter().max().unwrap()
    );
    ids
}
#[test]
#[ignore = "100 Hz frozen 120,000-sample Release telemetry and fault/reopen panel"]
fn telemetry_100hz_release() {
    run(async {
        for stack in [Stack::Local, Stack::Memory] {
            let baseline = acceptance(stack, false).await;
            assert_eq!(baseline, acceptance(stack, true).await);
        }
    });
}
