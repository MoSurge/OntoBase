use super::*;
use crate::program::{Atom, Rule, Term};
use futures_executor::block_on;
use futures_util::{future::join, stream, task::noop_waker};
use ontobase_id::EntityId;
use ontobase_metamodel::{
    Datatype, NodeShape, OntologyDefinition, PathStep, Property, PropertyShape,
};
use std::{
    future::Future,
    ops::Bound,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::Context,
    time::Duration,
};

fn n(i: u64) -> NodeId {
    NodeId::Entity(EntityId::new(0, i).unwrap())
}
fn e(i: u64) -> EncodedValue {
    EncodedValue::node(n(i))
}
fn ctx() -> AuthContext {
    AuthContext {
        snapshot: SnapshotView {
            branch: BranchName {
                tenant: TenantId(1),
                name: "main".into(),
            },
            commit: CommitEpoch(5),
            valid_at: Some(TimestampNs(10)),
        },
        principal: "reader".into(),
        namespace: "public".into(),
        policy_tags: Default::default(),
    }
}
fn edge(s: u64, p: u32, o: u64, id: u64) -> FactChange {
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            subject: n(s),
            predicate: PredId::new(p),
            object: e(o),
            handle: FactHandle {
                id: FactId::new(0, id).unwrap(),
                tenant: TenantId(1),
                kind: FactKind::Stated,
                namespace: "public".into(),
                trust: TrustTier::UserDirect,
                policy_tags: Arc::default(),
            },
            valid: ValidInterval::new(TimestampNs(0), None).unwrap(),
            confidence: Confidence::ONE,
            props_ref: None,
        },
    }
}
fn schema(shape: bool) -> (CompiledOntology, Program) {
    let mut m = OntologyDefinition::new(1, 1);
    for p in 2..=6 {
        m.tbox.predicates.insert(
            p,
            Property {
                name: format!("p{p}"),
                datatype: Datatype::Node,
                domain: None,
                range: None,
            },
        );
    }
    m.rbox.inverses.push((2, 3));
    m.rbox.same_as = Some(6);
    if shape {
        m.cbox.shapes.push(NodeShape {
            id: "must-reach".into(),
            target_nodes: vec![u64::from_be_bytes(n(1).to_be_bytes())],
            properties: vec![PropertyShape {
                path: vec![PathStep::Forward(2)],
                min_count: Some(1),
                ..Default::default()
            }],
            ..Default::default()
        });
    }
    let m = m.compile(Default::default()).unwrap();
    let atom = |p, a, b| Atom {
        subject: Term::Var(a),
        predicate: PredId::new(p),
        object: Term::Var(b),
    };
    let rules = vec![
        Rule {
            id: "base".into(),
            head: atom(4, 0, 1),
            body: vec![atom(2, 0, 1)],
        },
        Rule {
            id: "extend".into(),
            head: atom(4, 0, 2),
            body: vec![atom(2, 0, 1), atom(4, 1, 2)],
        },
    ];
    let p = Program::compile(&m, rules, Default::default()).unwrap();
    (m, p)
}
struct Reader;
#[async_trait]
impl SecurityEvaluator for Reader {
    async fn filter_facts(&self, ctx: &AuthContext, rows: &[FactHandle]) -> Result<RoaringBitmap> {
        Ok(rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.namespace == ctx.namespace && r.tenant == ctx.snapshot.branch.tenant)
            .map(|(i, _)| i as u32)
            .collect())
    }
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        unreachable!()
    }
}

/// Separate immutable subject and object indexes count every returned row.
/// Every persistence method (including legacy coverage certification) counts
/// the call even if the caller were to ignore its error.
#[derive(Default)]
struct Spy {
    out: BTreeMap<NodeId, Vec<FactRecord>>,
    incoming: BTreeMap<EncodedValue, Vec<FactRecord>>,
    writes: AtomicUsize,
    reads: AtomicUsize,
    unrelated: AtomicUsize,
    unrelated_probes: AtomicUsize,
    stall: AtomicBool,
    pending: AtomicUsize,
}
impl Spy {
    fn report(&self, scenario: &str) {
        eprintln!(
            "sandbox {scenario} indexed_reads={} unrelated_rows_visited={} persistence_calls={} pending_reads={}",
            self.reads.load(Ordering::SeqCst),
            self.unrelated.load(Ordering::SeqCst),
            self.writes.load(Ordering::SeqCst),
            self.pending.load(Ordering::SeqCst)
        );
    }
    fn new(rows: Vec<FactChange>) -> Self {
        let mut db = Self::default();
        for c in rows {
            db.out
                .entry(c.fact.subject)
                .or_default()
                .push(c.fact.clone());
            db.incoming.entry(c.fact.object).or_default().push(c.fact);
        }
        db
    }
    async fn scan<'r>(
        &self,
        rows: impl Iterator<Item = &'r FactRecord> + Send,
        v: SnapshotView,
    ) -> Result<FactStream> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.stall.load(Ordering::SeqCst) {
            struct Guard<'a>(&'a AtomicUsize);
            impl Drop for Guard<'_> {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            self.pending.fetch_add(1, Ordering::SeqCst);
            let _guard = Guard(&self.pending);
            std::future::pending::<()>().await;
        }
        let mut selected = vec![];
        for r in rows {
            if r.subject == n(999) {
                self.unrelated.fetch_add(1, Ordering::SeqCst);
            }
            if v.valid_at
                .is_none_or(|t| r.valid.start() <= t && r.valid.end().is_none_or(|end| t < end))
            {
                selected.push(Ok(CommittedFact {
                    committed_at: CommitEpoch(5),
                    fact: r.clone(),
                }));
            }
        }
        Ok(Box::pin(stream::iter(selected)))
    }
    fn write<T>(&self) -> Result<T> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        Err(Error::Unsupported {
            operation: "unexpected persistence",
        })
    }
}
#[async_trait]
impl StorageBackend for Spy {
    async fn scan_spo(&self, r: SpoRange, v: SnapshotView) -> Result<FactStream> {
        let (Bound::Included(lo), Bound::Included(hi)) = (r.start, r.end) else {
            panic!("unbound SPO scan")
        };
        assert_eq!(lo.subject, hi.subject);
        if lo.subject == n(999) {
            self.unrelated_probes.fetch_add(1, Ordering::SeqCst);
        }
        assert_eq!(lo.kind, FactKind::Stated);
        self.scan(
            self.out.get(&lo.subject).into_iter().flatten().filter(|f| {
                ((lo.predicate, lo.object)..=(hi.predicate, hi.object))
                    .contains(&(f.predicate, f.object))
            }),
            v,
        )
        .await
    }
    async fn scan_osp(&self, r: OspRange, v: SnapshotView) -> Result<FactStream> {
        if r.object == e(999) {
            self.unrelated_probes.fetch_add(1, Ordering::SeqCst);
        }
        assert_eq!(r.kind, FactKind::Stated);
        self.scan(self.incoming.get(&r.object).into_iter().flatten(), v)
            .await
    }
    async fn scan_pos(&self, _: PosRange, _: SnapshotView) -> Result<FactStream> {
        panic!("unbound predicate scan")
    }
    async fn check_stated_snapshot(&self, _: &SnapshotView) -> Result<()> {
        self.write()
    }
    async fn publish_entailed(
        &self,
        _: &BranchName,
        _: Option<CommitEpoch>,
        _: EntailedCheckpoint,
        _: Vec<FactChange>,
    ) -> Result<()> {
        self.write()
    }
    async fn apply_batch(&self, _: WriteBatch, _: WriteOptions) -> Result<CommitEpoch> {
        self.write()
    }
    async fn compact(&self, _: &BranchName, _: CompactionOptions) -> Result<CompactionReport> {
        self.write()
    }
    async fn apply_multimodal(
        &self,
        _: WriteBatch,
        _: MediaBatch,
        _: WriteOptions,
    ) -> Result<CommitEpoch> {
        self.write()
    }
    async fn import_segment(&self, _: &UnifiedSegment) -> Result<()> {
        self.write()
    }
    async fn intern_text(&self, _: &BranchName, _: &str) -> Result<u64> {
        self.write()
    }
    async fn resolve_text(&self, _: &BranchName, _: u64) -> Result<String> {
        unreachable!()
    }
    async fn l0_delta_overlay(&self, _: SnapshotView) -> Result<Arc<DeltaAdjacencyView>> {
        unreachable!()
    }
    async fn open_segment(&self, _: SegmentId) -> Result<Arc<UnifiedSegment>> {
        unreachable!()
    }
    async fn read_property(
        &self,
        _: PropsRef,
        _: PredId,
        _: SnapshotView,
    ) -> Result<Option<Bytes>> {
        unreachable!()
    }
}
fn request(changes: Vec<FactChange>) -> SandboxRequest {
    SandboxRequest {
        goal: L1Query {
            subject: Some(n(1)),
            predicate: PredId::new(4),
            object: None,
        },
        delta: OverlayDelta { changes },
        budget: Default::default(),
    }
}
fn reach(o: u64) -> Triple {
    Triple {
        subject: n(1),
        predicate: PredId::new(4),
        object: e(o),
    }
}

#[test]
fn week12_recursive_magic_opposite_overlays_only_visit_bound_component() {
    let (model, p) = schema(false);
    let edge23 = edge(2, 2, 3, 2);
    let db = Spy::new(vec![
        edge(1, 2, 2, 1),
        edge23.clone(),
        edge(3, 2, 2, 3),
        edge(999, 2, 1000, 999),
    ]);
    let mut shorter = edge23.clone();
    shorter.fact.valid = ValidInterval::new(TimestampNs(0), Some(TimestampNs(10))).unwrap();
    let insert = request(vec![edge(3, 2, 4, 4)]);
    let shorten = request(vec![shorter]);
    let pin = ctx();
    block_on(async {
        let (plus, minus) = join(
            simulate(&p, &model, &db, &Reader, &pin, &insert),
            simulate(&p, &model, &db, &Reader, &pin, &shorten),
        )
        .await;
        assert_eq!(plus.unwrap().added, BTreeSet::from([reach(4)]));
        assert_eq!(minus.unwrap().removed, BTreeSet::from([reach(3)]));
        assert_eq!(
            simulate(&p, &model, &db, &Reader, &pin, &request(vec![]))
                .await
                .unwrap(),
            SandboxOutcome::default()
        );
        let mut retract = edge23;
        retract.kind = ChangeKind::Retract;
        assert_eq!(
            simulate(&p, &model, &db, &Reader, &pin, &request(vec![retract]))
                .await
                .unwrap()
                .removed,
            BTreeSet::from([reach(3)])
        );
    });
    assert!(db.reads.load(Ordering::SeqCst) > 0);
    db.report("concurrent opposite overlays and subsequent reads");
    assert_eq!(db.unrelated.load(Ordering::SeqCst), 0);
    assert_eq!(db.writes.load(Ordering::SeqCst), 0);
}
#[test]
fn week12_shacl_forged_handle_timeout_and_cancel_drop_request_without_persistence() {
    let (m, p) = schema(true);
    let mut hidden = edge(2, 2, 3, 2);
    hidden.fact.handle.namespace = "secret".into();
    let db = Spy::new(vec![
        edge(1, 2, 2, 1),
        hidden.clone(),
        edge(999, 2, 1000, 1000),
    ]);
    let pin = ctx();
    block_on(async {
        let mut retract = edge(1, 2, 2, 1);
        retract.kind = ChangeKind::Retract;
        assert!(
            matches!(simulate(&p,&m,&db,&Reader,&pin,&request(vec![retract])).await,Err(Error::ConstraintViolations{violations}) if violations[0].shape_id=="must-reach")
        );
        let mut forged = hidden;
        forged.fact.handle.namespace = "public".into();
        forged.kind = ChangeKind::Retract;
        assert!(matches!(
            simulate(&p, &m, &db, &Reader, &pin, &request(vec![forged])).await,
            Err(Error::PermissionDenied)
        ));
        let mut timed = request(vec![edge(1, 2, 4, 4)]);
        timed.budget.timeout = Duration::ZERO;
        assert!(matches!(
            simulate(&p, &m, &db, &Reader, &pin, &timed).await,
            Err(Error::Timeout { .. })
        ));
    });
    let req = request(vec![edge(1, 2, 4, 4)]);
    db.stall.store(true, Ordering::SeqCst);
    let mut future = Box::pin(simulate(&p, &m, &db, &Reader, &pin, &req));
    assert!(
        future
            .as_mut()
            .poll(&mut Context::from_waker(&noop_waker()))
            .is_pending()
    );
    assert_eq!(db.pending.load(Ordering::SeqCst), 1);
    drop(future);
    assert_eq!(db.pending.load(Ordering::SeqCst), 0);
    db.report("SHACL rejection, forbidden replacement, timeout and cancellation");
    db.stall.store(false, Ordering::SeqCst);
    assert!(block_on(simulate(&p, &m, &db, &Reader, &pin, &req)).is_ok());
    assert_eq!(db.unrelated.load(Ordering::SeqCst), 0);
    assert_eq!(db.writes.load(Ordering::SeqCst), 0);
}

#[test]
fn week12_conflict_delta_follows_equality_targets_and_moved_rule_head() {
    let mut m = OntologyDefinition::new(1, 1);
    for p in 2..=7 {
        m.tbox.predicates.insert(
            p,
            Property {
                name: format!("p{p}"),
                datatype: Datatype::Node,
                domain: None,
                range: None,
            },
        );
    }
    m.rbox.same_as = Some(6);
    m.rbox.functional.insert(5);
    let m = m.compile(Default::default()).unwrap();
    // typeOf(owner, category) :- hosts(site, owner), class(site, category)
    let atom = |p, a, b| Atom {
        subject: Term::Var(a),
        predicate: PredId::new(p),
        object: Term::Var(b),
    };
    let rule = Rule {
        id: "category-at-owner".into(),
        head: atom(5, 1, 2),
        body: vec![atom(2, 0, 1), atom(3, 0, 2)],
    };
    let p = Program::compile(&m, vec![rule], Default::default()).unwrap();
    let mut req = request(vec![edge(40, 3, 3, 4)]);
    req.goal = L1Query {
        subject: Some(n(40)),
        predicate: PredId::new(3),
        object: None,
    };
    let db = Spy::new(vec![
        edge(40, 2, 9, 1),
        edge(9, 5, 2, 2),
        edge(999, 2, 1000, 999),
    ]);
    let delta = block_on(simulate(&p, &m, &db, &Reader, &ctx(), &req)).unwrap();
    assert_eq!(delta.conflicts_added.len(), 1);
    assert_eq!(delta.conflicts_added[0].left.subject, n(9));
    assert_eq!(
        delta.conflicts_added[0].valid,
        ReasoningSpan {
            start: 10,
            end: Some(11)
        }
    );
    assert_eq!(db.unrelated.load(Ordering::SeqCst), 0);
    assert_eq!(db.writes.load(Ordering::SeqCst), 0);

    // Neither endpoint of the hypothetical bridge owns the functional property.
    let db = Spy::new(vec![
        edge(9, 5, 2, 2),
        edge(9, 5, 3, 3),
        edge(999, 2, 1000, 999),
    ]);
    req.delta = OverlayDelta {
        changes: vec![edge(2, 6, 3, 5)],
    };
    req.goal = L1Query {
        subject: Some(n(2)),
        predicate: PredId::new(6),
        object: Some(e(3)),
    };
    let delta = block_on(simulate(&p, &m, &db, &Reader, &ctx(), &req)).unwrap();
    assert_eq!(delta.conflicts_removed.len(), 1);
    assert_eq!(delta.conflicts_removed[0].left.subject, n(9));
    let mut last = ctx();
    last.snapshot.valid_at = Some(TimestampNs(i64::MAX));
    let last_point = block_on(simulate(&p, &m, &db, &Reader, &last, &req)).unwrap();
    assert_eq!(
        last_point.conflicts_removed[0].valid,
        ReasoningSpan {
            start: i64::MAX,
            end: None
        }
    );
    assert_eq!(db.unrelated.load(Ordering::SeqCst), 0);
    assert_eq!(db.writes.load(Ordering::SeqCst), 0);
}

#[test]
fn week12_bound_join_reaches_alias_only_through_authorized_bridge() {
    let (m, p) = schema(false);
    let pin = ctx();
    let req = request(vec![edge(8, 2, 3, 88)]);
    for (ns, visible) in [("public", true), ("secret", false)] {
        let mut bridge = edge(2, 6, 8, 22);
        bridge.fact.handle.namespace = ns.into();
        let db = Spy::new(vec![edge(1, 2, 2, 1), bridge, edge(999, 2, 1000, 999)]);
        let delta = block_on(simulate(&p, &m, &db, &Reader, &pin, &req)).unwrap();
        assert_eq!(delta.added.contains(&reach(3)), visible);
        assert_eq!(db.unrelated.load(Ordering::SeqCst), 0);
        assert_eq!(db.writes.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn week12_sandbox_outcome_and_navigation_ignore_hidden_competitor_and_bridge() {
    let mut m = OntologyDefinition::new(1, 1);
    for p in [5, 6] {
        m.tbox.predicates.insert(
            p,
            Property {
                name: format!("p{p}"),
                datatype: Datatype::Node,
                domain: None,
                range: None,
            },
        );
    }
    m.rbox.same_as = Some(6);
    m.rbox.functional.insert(5);
    let m = m.compile(Default::default()).unwrap();
    let p = Program::compile(&m, vec![], Default::default()).unwrap();
    let mut req = request(vec![edge(1, 5, 2, 2)]);
    req.goal = L1Query {
        subject: Some(n(1)),
        predicate: PredId::new(5),
        object: None,
    };
    let clean = Spy::default();
    let expected = block_on(simulate(&p, &m, &clean, &Reader, &ctx(), &req)).unwrap();
    assert_eq!(
        expected.added,
        BTreeSet::from([triple(&req.delta.changes[0].fact)])
    );
    let mut hidden = vec![edge(1, 5, 44, 44), edge(1, 6, 999, 99)];
    for h in &mut hidden {
        h.fact.handle.namespace = "secret".into();
    }
    hidden.push(edge(999, 5, 888, 888));
    let db = Spy::new(hidden);
    assert_eq!(
        block_on(simulate(&p, &m, &db, &Reader, &ctx(), &req)).unwrap(),
        expected
    );
    assert_eq!(db.unrelated.load(Ordering::SeqCst), 0);
    assert_eq!(db.unrelated_probes.load(Ordering::SeqCst), 0);
    assert_eq!(db.writes.load(Ordering::SeqCst), 0);
}

#[test]
fn week12_disjoint_classes_follow_hypothetical_subject_bridge_in_both_directions() {
    let mut m = OntologyDefinition::new(1, 1);
    let class = |i| NodeId::Concept(ConceptId::new(0, i).unwrap());
    let word = |i| u64::from_be_bytes(class(i).to_be_bytes());
    for i in [1, 2] {
        m.tbox.classes.insert(word(i), format!("class{i}"));
    }
    m.tbox.disjoint_classes.push((word(1), word(2)));
    m.tbox.predicates.insert(
        6,
        Property {
            name: "sameAs".into(),
            datatype: Datatype::Node,
            domain: None,
            range: None,
        },
    );
    m.rbox.same_as = Some(6);
    let m = m.compile(Default::default()).unwrap();
    let p = Program::compile(&m, vec![], Default::default()).unwrap();
    let mut rows = vec![edge(2, 1, 0, 21), edge(3, 1, 0, 31)];
    rows[0].fact.object = EncodedValue::node(class(1));
    rows[1].fact.object = EncodedValue::node(class(2));
    let bridge = edge(2, 6, 3, 23);
    let db = Spy::new(rows.clone());
    let mut req = request(vec![bridge.clone()]);
    req.goal = L1Query {
        subject: Some(n(2)),
        predicate: PredId::new(6),
        object: Some(e(3)),
    };
    let added = block_on(simulate(&p, &m, &db, &Reader, &ctx(), &req)).unwrap();
    assert_eq!(added.conflicts_added.len(), 1);
    assert_eq!(added.conflicts_added[0].kind, ConflictKind::DisjointClasses);
    rows.push(bridge);
    let db = Spy::new(rows);
    req.delta.changes[0].kind = ChangeKind::Retract;
    let removed = block_on(simulate(&p, &m, &db, &Reader, &ctx(), &req)).unwrap();
    assert_eq!(removed.conflicts_removed, added.conflicts_added);
    assert!(removed.conflicts_added.is_empty());
}

#[test]
fn week12_budget_counts_both_worlds_and_diagnostics_in_one_request() {
    let mut m = OntologyDefinition::new(1, 1);
    for p in [2, 4] {
        m.tbox.predicates.insert(
            p,
            Property {
                name: format!("p{p}"),
                datatype: Datatype::Node,
                domain: None,
                range: None,
            },
        );
    }
    m.rbox.functional.insert(4);
    let m = m.compile(Default::default()).unwrap();
    let atom = |p| Atom {
        subject: Term::Var(0),
        predicate: PredId::new(p),
        object: Term::Var(1),
    };
    let p = Program::compile(
        &m,
        vec![Rule {
            id: "role".into(),
            head: atom(4),
            body: vec![atom(2)],
        }],
        Default::default(),
    )
    .unwrap();
    let rows: Rows = [edge(1, 2, 2, 1), edge(1, 2, 3, 2)]
        .into_iter()
        .map(|e| (Source::from(&e.fact), e.fact))
        .collect();
    let goal = Demand {
        subject: Some(e(1)),
        predicate: PredId::new(4),
        object: None,
    };
    let mut single = Limits::new(CommitEpoch(5), Default::default());
    let terms = BTreeMap::new();
    let (_, records) = view(&p, goal, rows.clone(), &terms, TimestampNs(10), &mut single).unwrap();
    assert_eq!(records.len(), 1);
    assert!(single.derived > 0);
    for (resource, budget) in [
        (
            "derivations",
            Budget {
                max_derived: 2 * single.derived - 1,
                ..Default::default()
            },
        ),
        (
            "candidates",
            Budget {
                max_candidates: 2 * single.steps - 1,
                ..Default::default()
            },
        ),
        (
            "bytes",
            Budget {
                max_bytes: 2 * single.bytes - 1,
                ..Default::default()
            },
        ),
    ] {
        let mut limits = Limits::new(CommitEpoch(5), budget);
        view(&p, goal, rows.clone(), &terms, TimestampNs(10), &mut limits).unwrap();
        let error = view(&p, goal, rows.clone(), &terms, TimestampNs(10), &mut limits).unwrap_err();
        assert!(
            matches!(error,Error::ReasoningBudget{resource:actual,..} if actual==resource),
            "{error:?}"
        );
    }
}
