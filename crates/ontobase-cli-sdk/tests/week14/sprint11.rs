//! Frozen CHK-03 fixture. The oracle uses only the input prefix and integer time.
use super::*;
use ontobase_runtime::{OntoBase, memory::SlotCommand};
use std::{
    ops::Bound,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Copy, Debug)]
pub(super) enum Stack {
    Local,
    Memory,
}
pub(super) struct Fixture {
    pub db: OntoBase,
    pub ctx: AuthContext,
    pub version: BranchVersion,
    pub slot: MemorySlot,
    pub on: EncodedValue,
    fault: Option<Arc<adapters::ScopedScheduler>>,
    path: PathBuf,
    mem: Option<Arc<memory::Memory>>,
}
const ROOT: u64 = 8;
const OTHER: u64 = 9;
const SECOND_ROOT: u32 = 7;
const R: u32 = 8;
const SECOND_NS: i64 = 1_000_000_000;
fn predicate_rule(name: &str, body: u32, head: u32) -> Rule {
    let atom = |p| Atom {
        subject: Term::Var(0),
        predicate: PredId::new(p),
        object: Term::Const(EncodedValue::node(n(ROOT))),
    };
    Rule {
        id: name.into(),
        head: atom(head),
        body: vec![atom(body)],
    }
}
impl Fixture {
    pub async fn open(stack: Stack, path: &Path) -> Self {
        let mut model = model();
        for (id, name) in [(SECOND_ROOT, "alternate_root"), (R, "recursive")] {
            model.tbox.predicates.insert(
                id,
                Property {
                    name: name.into(),
                    datatype: Datatype::Node,
                    domain: None,
                    range: None,
                },
            );
        }
        model.functional_at_time.insert(STATUS);
        let branch = BranchName {
            tenant: TENANT,
            name: "main".into(),
        };
        let mem = matches!(stack, Stack::Memory)
            .then(|| Arc::new(memory::Memory::new(branch.clone(), &model)));
        Self::assemble(path, branch, model, mem).await
    }
    pub(super) async fn assemble(
        path: &Path,
        branch: BranchName,
        model: OntologyDefinition,
        mem: Option<Arc<memory::Memory>>,
    ) -> Self {
        let (storage, catalog): (Arc<dyn StorageBackend>, Arc<dyn CatalogControlPlane>) =
            if let Some(m) = &mem {
                (m.clone(), m.clone())
            } else {
                let local = Arc::new(LocalStorage::open(path, [PredId::new(STATUS)]).unwrap());
                assert_eq!(local.ensure_main(TENANT).unwrap(), branch);
                let mut next = local.read_manifest(&branch, None).await.unwrap();
                if next.schema.0 == 0 {
                    local.register_ontology(TENANT, &model).unwrap();
                    let expected_head = next.commit;
                    next.commit.0 += 1;
                    next.schema = SchemaEpoch(1);
                    local
                        .commit_manifest(ManifestDelta {
                            expected_head,
                            next,
                        })
                        .await
                        .unwrap();
                }
                (local.clone(), local)
            };
        let rules = vec![
            predicate_rule("slot-A", STATUS, FLAG),
            predicate_rule("other-root", SECOND_ROOT, FLAG),
            predicate_rule("q-r", FLAG, R),
            predicate_rule("r-q", R, FLAG),
        ];
        let engine = Arc::new(
            ReasoningSession::open(
                storage.clone(),
                catalog.clone(),
                branch.clone(),
                None,
                rules,
                Default::default(),
                Default::default(),
            )
            .await
            .unwrap(),
        );
        let security: Arc<dyn SecurityEvaluator> = if mem.is_some() {
            Arc::new(Access::<true> { reads: 0.into() })
        } else {
            Arc::new(Access::<false> { reads: 0.into() })
        };
        let kbox = Arc::new(
            KBox::new(
                storage.clone(),
                catalog.clone(),
                security.clone(),
                Default::default(),
            )
            .unwrap(),
        );
        let table = TableHandle {
            mapping: VirtualMappingId("records".into()),
            provider: "arrow".into(),
            resource: "memory-records".into(),
            columns: Arc::default(),
        };
        let fault = mem.as_ref().map(|_| {
            Arc::new(adapters::ScopedScheduler::new(
                branch.clone(),
                engine.clone(),
            ))
        });
        let (reasoner, action_runtime, federation): (
            Arc<dyn ReasoningScheduler>,
            Arc<dyn ActionRuntime>,
            Arc<dyn FederationProvider>,
        ) = if let Some(scheduler) = &fault {
            (
                scheduler.clone(),
                Arc::new(adapters::ScopedActions::new(
                    branch.clone(),
                    "operator".into(),
                    kbox,
                )),
                Arc::new(Tables::<true>(table, 0.into())),
            )
        } else {
            (engine, kbox, Arc::new(Tables::<false>(table, 0.into())))
        };
        let db = OntoBaseBuilder {
            storage,
            catalog,
            security,
            reasoner,
            action_runtime,
            federation,
        }
        .build();
        let version = db.catalog().branch_version(&branch).await.unwrap();
        db.reasoner()
            .submit_committed(&branch, version.head)
            .await
            .unwrap();
        let ctx = AuthContext {
            snapshot: SnapshotView {
                branch,
                commit: version.head,
                valid_at: Some(TimestampNs(0)),
            },
            principal: "operator".into(),
            namespace: "records".into(),
            policy_tags: Default::default(),
        };
        Self {
            db,
            ctx,
            version,
            slot: MemorySlot {
                subject: n(1),
                predicate: PredId::new(STATUS),
            },
            on: EncodedValue::node(n(ROOT)),
            path: path.into(),
            mem,
            fault,
        }
    }
    pub async fn restart(self) -> Self {
        let path = self.path.clone();
        let branch = self.version.branch.clone();
        let mem = self.mem.clone();
        let model = OntologyDefinition::from_bytes(
            &self
                .db
                .catalog()
                .read_ontology(TENANT, self.version.schema)
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        drop(self);
        Self::assemble(&path, branch, model, mem).await
    }
    pub async fn refresh(&mut self) {
        self.version = self
            .db
            .catalog()
            .branch_version(&self.ctx.snapshot.branch)
            .await
            .unwrap();
        self.ctx.snapshot.commit = self.version.head;
    }
    pub fn interrupt_next_notification(&self) {
        self.fault
            .as_ref()
            .unwrap()
            .interrupt_submit
            .store(true, Ordering::Release);
    }
    fn command(&self, key: &str, t: i64, value: Option<EncodedValue>) -> SlotCommand {
        SlotCommand {
            generation: self.version.generation,
            schema: self.version.schema,
            key: key.into(),
            slot: self.slot,
            at: TimestampNs(t),
            value,
            trust: TrustTier::UserDirect,
            policy_tags: Arc::default(),
            origins: vec![],
        }
    }
    async fn change(&mut self, cmd: &SlotCommand) -> Result<ActionReceipt> {
        self.ctx.snapshot.valid_at = Some(cmd.at);
        let r = self
            .db
            .transition_memory(&self.ctx, cmd, ActionControl::new(Duration::from_secs(30)))
            .await?;
        self.refresh().await;
        Ok(r)
    }
}

async fn facts(db: &OntoBase, view: &SnapshotView) -> Vec<FactRecord> {
    db.storage()
        .scan_spo(
            SpoRange {
                start: Bound::Unbounded,
                end: Bound::Unbounded,
            },
            view.clone(),
        )
        .await
        .unwrap()
        .map_ok(|r| r.fact)
        .try_collect()
        .await
        .unwrap()
}
fn active_id(r: &ActionReceipt) -> FactId {
    FactId::from_be_bytes(r.output.as_ref().try_into().unwrap()).unwrap()
}
fn goal(p: u32) -> ReasoningTriple {
    ReasoningTriple {
        subject: n(1),
        predicate: PredId::new(p),
        object: EncodedValue::node(n(ROOT)),
    }
}
async fn assert_slice(f: &Fixture, ctx: &AuthContext, id: Option<FactId>) {
    for p in [FLAG, R] {
        let proof =
            f.db.explain_reasoning(ctx, goal(p), Default::default())
                .await
                .unwrap();
        match id {
            None => assert!(
                proof.is_none(),
                "unsupported recursive proof at {:?}",
                ctx.snapshot
            ),
            Some(id) => {
                let proof = proof.unwrap();
                assert!(!proof.result.proofs.is_empty());
                assert!(
                    proof
                        .result
                        .proofs
                        .iter()
                        .all(|p| p.leaves.as_slice() == [id])
                );
            }
        }
    }
}
// All fixture endpoints are live. Row permissions still go through the composed
// source-aware security plugin, including every leaf of each recursive proof.
struct PinnedEvidence<'a>(&'a dyn SecurityEvaluator);
#[async_trait]
impl QueryEvidence for PinnedEvidence<'_> {
    fn visible_endpoints(&self, _: ReasoningTriple) -> Result<bool> {
        Ok(true)
    }
    async fn allowed(&self, ctx: &AuthContext, rows: &[FactRecord]) -> Result<RoaringBitmap> {
        let handles = rows.iter().map(|r| r.handle.clone()).collect::<Vec<_>>();
        self.0.filter_facts(ctx, &handles).await
    }
}
async fn audit(stack: Stack, steps: usize) {
    let path = tempfile::tempdir().unwrap();
    let mut f = Fixture::open(stack, path.path()).await;
    let mut commits = vec![f.version.head];
    let mut ids = Vec::new();
    let off = EncodedValue::node(n(OTHER));
    for i in 0..=steps {
        let cmd = f.command(
            &format!("switch-{i}"),
            i as i64 * SECOND_NS,
            Some(if i % 2 == 0 { f.on } else { off }),
        );
        let receipt = f.change(&cmd).await.unwrap();
        assert_eq!(f.change(&cmd).await.unwrap(), receipt);
        assert_eq!(f.version.head, receipt.commit);
        f.db.reasoner()
            .wait_entailed(receipt.commit, Duration::from_secs(30))
            .await
            .unwrap();
        commits.push(receipt.commit);
        ids.push(active_id(&receipt));
    }
    assert_eq!(
        ids.iter().collect::<std::collections::BTreeSet<_>>().len(),
        ids.len()
    );
    f = f.restart().await;
    let mut points = [0usize; 3];
    let mut histories = [0usize; 2];
    for (prefix, &commit) in commits.iter().enumerate() {
        let mut ctx = f.ctx.clone();
        ctx.snapshot.commit = commit;
        ctx.snapshot.valid_at = None;
        let manifest =
            f.db.catalog()
                .read_manifest(&ctx.snapshot.branch, Some(commit))
                .await
                .unwrap();
        let pinned =
            f.db.reasoner()
                .pin_query(&manifest, EntailmentRead::ReadMyWrites, Default::default())
                .await
                .unwrap();
        assert_eq!(pinned.epoch(), commit);
        if steps == 100 && prefix == 0 {
            let schema =
                f.db.catalog()
                    .read_ontology(TENANT, manifest.schema)
                    .await
                    .unwrap()
                    .unwrap();
            println!(
                "chk03_fixture stack={stack:?} branch={} generation={} schema={} schema_blake3={} program_fingerprint={}",
                manifest.branch.name,
                f.version.generation,
                manifest.schema.0,
                blake3::hash(&schema),
                blake3::Hash::from_bytes(pinned.rules())
            );
        }
        let evidence = PinnedEvidence(f.db.security());
        let all = facts(&f.db, &ctx.snapshot).await;
        let history = all
            .iter()
            .filter(|r| r.handle.kind == FactKind::Stated)
            .collect::<Vec<_>>();
        assert_eq!(history.len(), prefix);
        let expected_interval = |j: usize| {
            ValidInterval::new(
                TimestampNs(j as i64 * SECOND_NS),
                (j + 1 < prefix).then_some(TimestampNs((j + 1) as i64 * SECOND_NS)),
            )
            .unwrap()
        };
        for (j, id) in ids.iter().take(prefix).enumerate() {
            let row = history.iter().find(|r| r.handle.id == *id).unwrap();
            assert_eq!(row.valid, expected_interval(j));
            assert_eq!(row.object, if j % 2 == 0 { f.on } else { off });
            histories[j % 2] += 1;
            if steps == 100 && prefix == ids.len() {
                println!(
                    "chk03_interval stack={stack:?} ordinal={j} fact={} value={} start_ns={} end_ns={:?}",
                    u64::from_be_bytes(id.to_be_bytes()),
                    if j % 2 == 0 { "A" } else { "B" },
                    row.valid.start().0,
                    row.valid.end().map(|t| t.0)
                );
            }
        }
        for boundary in 0..=steps {
            for delta in [-1, 0, 1] {
                let t = boundary as i64 * SECOND_NS + delta;
                ctx.snapshot.valid_at = Some(TimestampNs(t));
                let idx =
                    (t >= 0 && prefix > 0).then(|| ((t / SECOND_NS) as usize).min(prefix - 1));
                let rows = facts(&f.db, &ctx.snapshot).await;
                let stated = rows
                    .iter()
                    .filter(|r| r.handle.kind == FactKind::Stated)
                    .collect::<Vec<_>>();
                let inferred =
                    f.db.storage()
                        .inferred_facts(ctx.snapshot.clone())
                        .await
                        .unwrap();
                assert_eq!(stated.len(), usize::from(idx.is_some()));
                if let Some(j) = idx {
                    assert_eq!(stated[0].handle.id, ids[j]);
                    assert_eq!(stated[0].valid, expected_interval(j));
                    assert_eq!(stated[0].object, if j % 2 == 0 { f.on } else { off });
                }
                let root = idx.filter(|j| j % 2 == 0);
                assert_eq!(inferred.len(), if root.is_some() { 2 } else { 0 });
                if root.is_some() {
                    for p in [FLAG, R] {
                        assert!(inferred.iter().any(|r| r.predicate == PredId::new(p)
                            && r.subject == n(1)
                            && r.object == f.on));
                    }
                }
                for p in [FLAG, R] {
                    let proof = pinned
                        .explain(
                            &ctx,
                            goal(p),
                            Default::default(),
                            &evidence,
                            Default::default(),
                        )
                        .await
                        .unwrap();
                    if let Some(j) = root {
                        let proof = proof.unwrap();
                        assert!(!proof.result.proofs.is_empty());
                        assert!(
                            proof
                                .result
                                .proofs
                                .iter()
                                .all(|p| p.leaves.as_slice() == [ids[j]])
                        );
                    } else {
                        assert!(proof.is_none());
                    }
                }
                points[idx.map_or(2, |j| j % 2)] += 1;
            }
        }
        if steps == 100 {
            println!(
                "chk03_slice stack={stack:?} prefix={prefix} epoch={} history_rows={} point_checks=303 differences=0",
                commit.0,
                history.len()
            );
        }
    }
    if steps == 100 {
        assert_eq!(points, [15402, 15100, 404]);
        assert_eq!(histories, [2601, 2550]);
    }
    println!(
        "CHK-03 stack={stack:?} snapshots={} points={} A={} B={} absent={} historical_A={} historical_B={} distinct_ids={} residual_inferred_or_proofs=0",
        commits.len(),
        points.iter().sum::<usize>(),
        points[0],
        points[1],
        points[2],
        histories[0],
        histories[1],
        ids.len()
    );
}
#[test]
fn managed_recursive_memory_smoke() {
    run(async {
        for stack in [Stack::Local, Stack::Memory] {
            audit(stack, 4).await;
        }
    });
}
fn run(task: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(task);
}
#[test]
#[ignore = "full 102-snapshot CHK-03 Release acceptance"]
fn chk03_release() {
    run(async {
        for stack in [Stack::Local, Stack::Memory] {
            audit(stack, 100).await;
        }
    });
}

#[test]
fn managed_lifecycle_boundaries_and_independent_recursive_root() {
    run(async {
        for stack in [Stack::Local, Stack::Memory] {
            let dir = tempfile::tempdir().unwrap();
            let mut f = Fixture::open(stack, dir.path()).await;
            let ctl = || ActionControl::new(Duration::from_secs(20));
            let denied = |f: &Fixture| {
                let mut x = f.ctx.clone();
                x.principal = "viewer".into();
                x
            };
            let mut hidden = f.command("private", -10, Some(f.on));
            let mut tags = PolicyTagSet::default();
            tags.insert("secret".into());
            hidden.policy_tags = Arc::new(tags.clone());
            assert!(matches!(
                f.db.transition_memory(&denied(&f), &hidden, ctl()).await,
                Err(Error::PermissionDenied)
            ));
            f.ctx.policy_tags = tags;
            let a = active_id(&f.change(&hidden).await.unwrap());
            let mut viewer = denied(&f);
            viewer.policy_tags.clear();
            assert!(matches!(
                f.db.transition_memory(&viewer, &hidden, ctl()).await,
                Err(Error::PermissionDenied)
            ));
            let clash = f.command("zero", -10, None);
            assert!(matches!(
                f.change(&clash).await,
                Err(Error::MemoryTimelineConflict)
            ));
            let off = f.command("close", -1, None);
            f.change(&off).await.unwrap();
            let late = f.command("late", -2, Some(f.on));
            assert!(matches!(
                f.change(&late).await,
                Err(Error::MemoryTimelineConflict)
            ));
            let adjacent = f.command("adjacent", -1, Some(f.on));
            let b = active_id(&f.change(&adjacent).await.unwrap());
            let end = f.command("end", 1, None);
            f.change(&end).await.unwrap();
            let gap = f.command("gap", 10, Some(f.on));
            let c = active_id(&f.change(&gap).await.unwrap());
            assert_eq!(std::collections::BTreeSet::from([a, b, c]).len(), 3);
            let ranking = ontobase_runtime::memory::MemoryRanking {
                version: 1,
                decay: ontobase_runtime::memory::DecayPolicy::new(0.5, 0.1, 2, 1.).unwrap(),
                cold_below: 0.2,
            };
            let recalled =
                f.db.recall_memory(&f.ctx, &[a, b, c], ranking)
                    .await
                    .unwrap();
            assert_eq!(recalled.len(), 1);
            assert_eq!(recalled[0].fact.handle.id, c);
            assert_eq!(
                recalled[0].tier,
                ontobase_runtime::memory::MemoryTier::Semantic
            );
            assert!(recalled[0].proofs.is_empty());
            let mut historic = f.ctx.clone();
            historic.snapshot.valid_at = None;
            let ranges = facts(&f.db, &historic.snapshot)
                .await
                .into_iter()
                .filter(|r| r.handle.kind == FactKind::Stated)
                .map(|r| (r.handle.id, (r.valid.start().0, r.valid.end().map(|e| e.0))))
                .collect::<std::collections::BTreeMap<_, _>>();
            assert_eq!(ranges[&a], (-10, Some(-1)));
            assert_eq!(ranges[&b], (-1, Some(1)));
            assert_eq!(ranges[&c], (10, None));
            // This witness does not use the managed slot or its FactId.
            let mut witness = fact(17, 1, SECOND_ROOT, f.on, TrustTier::UserDirect);
            let alt_id = witness.fact.handle.id;
            let publish = |f: &Fixture| WriteOptions {
                branch: f.version.branch.clone(),
                expected_head: Some(f.version.head),
            };
            let commit =
                f.db.apply_and_entail(
                    WriteBatch {
                        changes: vec![witness.clone()],
                        ..Default::default()
                    },
                    publish(&f),
                )
                .await
                .unwrap();
            commit.entailment.unwrap();
            f.refresh().await;
            let last = f.command("last", 11, None);
            f.change(&last).await.unwrap();
            assert_slice(&f, &f.ctx, Some(alt_id)).await;
            witness.kind = ChangeKind::Retract;
            let commit =
                f.db.apply_and_entail(
                    WriteBatch {
                        changes: vec![witness],
                        ..Default::default()
                    },
                    publish(&f),
                )
                .await
                .unwrap();
            commit.entailment.unwrap();
            f.refresh().await;
            assert_slice(&f, &f.ctx, None).await;
        }
    });
}

#[test]
fn committed_source_survives_interrupted_notification() {
    run(async {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Fixture::open(Stack::Memory, dir.path()).await;
        let old = f.version.head;
        f.interrupt_next_notification();
        let cmd = f.command("lost-notification", 0, Some(f.on));
        let epoch = match f.change(&cmd).await {
            Err(Error::SourceCommitted { epoch, .. }) => epoch,
            other => panic!("expected durable source, got {other:?}"),
        };
        assert!(epoch > old);
        assert_eq!(
            f.db.storage()
                .entailed_checkpoint(&f.version.branch, None)
                .await
                .unwrap()
                .unwrap()
                .epoch,
            old
        );
        f.refresh().await;
        assert_eq!(f.version.head, epoch);
        let receipt = f.change(&cmd).await.unwrap();
        assert_eq!(receipt.commit, epoch);
        assert_eq!(f.version.head, epoch);
        assert_eq!(
            f.db.storage()
                .entailed_checkpoint(&f.version.branch, None)
                .await
                .unwrap()
                .unwrap()
                .epoch,
            epoch
        );
        assert_slice(&f, &f.ctx, Some(active_id(&receipt))).await;
    });
}

#[test]
fn competing_replacements_publish_one_complete_timeline() {
    run(async {
        for stack in [Stack::Local, Stack::Memory] {
            let dir = tempfile::tempdir().unwrap();
            let mut f = Fixture::open(stack, dir.path()).await;
            let seed = f.command("initial", 0, Some(f.on));
            let id = active_id(&f.change(&seed).await.unwrap());
            let mut saved = f.ctx.snapshot.clone();
            saved.valid_at = Some(TimestampNs(20));
            let old = saved.commit;
            let start = Arc::new(std::sync::Barrier::new(3));
            let mut workers = Vec::new();
            for i in [9, 10] {
                let command = f.command(&format!("race-{i}"), 10, Some(EncodedValue::node(n(i))));
                let db = f.db.clone();
                let mut ctx = f.ctx.clone();
                ctx.snapshot.valid_at = Some(command.at);
                let barrier = start.clone();
                workers.push(std::thread::spawn(move || {
                    barrier.wait();
                    tokio::runtime::Builder::new_current_thread()
                        .enable_time()
                        .build()
                        .unwrap()
                        .block_on(db.transition_memory(
                            &ctx,
                            &command,
                            ActionControl::new(Duration::from_secs(20)),
                        ))
                }));
            }
            start.wait();
            for _ in 0..8 {
                let v = f.db.catalog().branch_version(&saved.branch).await.unwrap();
                let mut history = saved.clone();
                history.commit = v.head;
                history.valid_at = None;
                let mut rows = facts(&f.db, &history)
                    .await
                    .into_iter()
                    .filter(|r| r.handle.kind == FactKind::Stated)
                    .collect::<Vec<_>>();
                rows.sort_by_key(|r| r.valid.start());
                assert_eq!(rows[0].handle.id, id);
                if v.head == old {
                    assert_eq!(rows.len(), 1);
                    assert!(rows[0].valid.end().is_none());
                } else {
                    assert_eq!(rows.len(), 2);
                    assert_eq!(rows[0].valid.end(), Some(TimestampNs(10)));
                    assert_eq!(rows[1].valid.start(), TimestampNs(10));
                    assert!(rows[1].valid.end().is_none());
                }
                let pinned = facts(&f.db, &saved).await;
                assert_eq!(
                    pinned
                        .iter()
                        .filter(|r| r.handle.kind == FactKind::Stated)
                        .map(|r| r.handle.id)
                        .collect::<Vec<_>>(),
                    vec![id]
                );
            }
            let mut wins = 0;
            for worker in workers {
                match worker.join().unwrap() {
                    Ok(_) => wins += 1,
                    Err(Error::Conflict { .. } | Error::Fenced) => {}
                    other => panic!("unexpected competing result {other:?}"),
                }
            }
            assert_eq!(wins, 1);
            f.refresh().await;
            assert_eq!(f.version.head.0, old.0 + 1);
        }
    });
}

#[test]
fn three_memory_tiers_across_injected_stacks() {
    use ontobase_runtime::memory::*;
    run(async {
        let mut panels = Vec::new();
        let ctl = || ActionControl::new(Duration::from_secs(30));
        for stack in [Stack::Local, Stack::Memory] {
            let dir = tempfile::tempdir().unwrap();
            let mut model =
                OntologyDefinition::from_bytes(include_bytes!("../fixtures/chk08-ontology.json"))
                    .unwrap();
            model.actions.push(ActionContract {
                name: "review".into(),
                input_class: u64::from_be_bytes(class().to_be_bytes()),
                preconditions: vec![],
                risk: Risk::AutoCommit,
                wire: None,
                module_digest: Some(*blake3::hash(ECHO).as_bytes()),
            });
            let branch = BranchName {
                tenant: TENANT,
                name: "main".into(),
            };
            let memory = matches!(stack, Stack::Memory)
                .then(|| Arc::new(memory::Memory::new(branch.clone(), &model)));
            let mut f = Fixture::assemble(dir.path(), branch, model, memory).await;
            let valid = ValidInterval::new(TimestampNs(0), None).unwrap();
            let ep = Episode {
                generation: f.version.generation,
                schema: f.version.schema,
                session: "dialog".into(),
                event: "observation".into(),
                valid,
                body_predicate: PredId::new(4),
                model_id: 1,
                text: "a persisted session observation".into(),
                links: vec![],
                policy_tags: Arc::default(),
            };
            let receipt = f.db.append_episode(&f.ctx, &ep, ctl()).await.unwrap();
            f.refresh().await;
            let words = receipt.output.as_chunks::<8>().0;
            let source = ExtractionSource {
                passage: NodeId::from_be_bytes(words[0]).unwrap(),
                body: FactId::from_be_bytes(words[1]).unwrap(),
            };
            let mut ids = vec![source.body];
            for (i, tier) in [
                MemoryTier::Semantic,
                MemoryTier::Procedural {
                    template_version: 1,
                    catalog_object: "review".into(),
                },
            ]
            .into_iter()
            .enumerate()
            {
                let job = Consolidation {
                    generation: f.version.generation,
                    schema: f.version.schema,
                    source_epoch: f.version.head,
                    key: format!("derive-{i}").into(),
                    version: 1,
                    tier,
                    subject: n(60),
                    class: ConceptId::new(TENANT.0, 1).unwrap(),
                    predicate: PredId::new(if i == 0 { 5 } else { 9 }),
                    document: Bytes::from_static(
                        br#"{"identity":["subject"],"title":["result"],"status":["draft"]}"#,
                    ),
                    valid,
                    policy_tags: Arc::default(),
                    origins: vec![ExtractionSupport {
                        source,
                        evidence: vec![],
                    }],
                };
                let receipt = f.db.consolidate_memory(&f.ctx, &job, ctl()).await.unwrap();
                ids.push(active_id(&receipt));
                f.refresh().await;
            }
            let policy = MemoryRanking {
                version: 1,
                decay: DecayPolicy::new(0.5, 0.05, 4, 1.).unwrap(),
                cold_below: 0.4,
            };
            let old = f.ctx.clone();
            let rows = f.db.recall_memory(&old, &ids, policy).await.unwrap();
            assert_eq!(rows.len(), 3);
            assert!(
                rows.iter()
                    .all(|r| r.fact.handle.trust == TrustTier::ExternalUntrusted)
            );
            assert_eq!(rows.iter().filter(|r| r.proofs.len() == 1).count(), 2);
            f.db.end_episode(&f.ctx, source, None, "retract", ctl())
                .await
                .unwrap();
            f.refresh().await;
            assert!(
                f.db.recall_memory(&f.ctx, &ids, policy)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                f.db.recall_memory(&old, &ids, policy).await.unwrap().len(),
                3
            );
            panels.push(
                rows.into_iter()
                    .map(|r| (r.tier, r.proofs.len(), r.weight))
                    .collect::<Vec<_>>(),
            );
            println!(
                "three_tiers stack={stack:?} visible_before=3 visible_after_retract=0 historical_visible=3"
            );
        }
        assert_eq!(panels[0], panels[1]);
    });
}
