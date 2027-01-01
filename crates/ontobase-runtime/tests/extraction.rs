//! CHK-08 is counted by distinct adversarial documents, through both the
//! official grammar and the independently enforced write boundary.
#[path = "chk08/corpus.rs"]
mod corpus;
#[path = "extraction/grounding.rs"]
mod grounding;
#[path = "memory_tiers/cases.rs"]
mod sprint11;
use futures_util::TryStreamExt;
use grounding::{custom_analyzer, seal_custom_text};
use ontobase_id::EntityId;
use ontobase_reasoner::ReasoningSession;
use ontobase_runtime::{OntoBase, OntoBaseBuilder, extraction::*};
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;
use std::{collections::BTreeMap, ops::Bound, path::Path, sync::Arc, time::Duration};
const TENANT: TenantId = TenantId(7);
const PASSAGE: u64 = 10;
const BODY: u64 = 11;
const PRIVATE: u64 = 12;
const EXPIRED: u64 = 13;
fn node(seq: u64) -> NodeId {
    NodeId::Entity(EntityId::new(7, seq).unwrap())
}
fn class(seq: u64) -> NodeId {
    NodeId::Concept(ConceptId::new(7, seq).unwrap())
}
fn word(n: NodeId) -> u64 {
    u64::from_be_bytes(n.to_be_bytes())
}
fn id(seq: u64) -> FactId {
    FactId::new(7, seq).unwrap()
}
fn p(n: u32) -> PredId {
    PredId::new(n)
}
fn ctl() -> ActionControl {
    ActionControl::new(Duration::from_secs(30))
}
struct Guard {
    grant_rotation: Option<Arc<std::sync::atomic::AtomicU64>>,
}
#[async_trait]
impl SecurityEvaluator for Guard {
    async fn memory_access_domain(&self, c: &AuthContext) -> Result<Option<Bytes>> {
        Ok(self.grant_rotation.as_ref().map(|r| {
            if c.snapshot.commit.0 < r.load(std::sync::atomic::Ordering::Acquire) {
                Bytes::from_static(b"original")
            } else {
                Bytes::from_static(b"revised")
            }
        }))
    }
    async fn authorize_memory_slot(&self, c: &AuthContext, slot: MemorySlot) -> Result<()> {
        if c.principal.as_ref() == "editor" && slot.predicate == p(41) {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    async fn filter_facts(&self, c: &AuthContext, rows: &[FactHandle]) -> Result<RoaringBitmap> {
        Ok(rows
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.tenant == c.snapshot.branch.tenant
                    && r.namespace == c.namespace
                    && r.policy_tags.is_subset(&c.policy_tags)
            })
            .map(|(i, _)| i as u32)
            .collect())
    }
    async fn historical_grants(&self, c: &AuthContext, rs: &[FactHandle]) -> Result<HistoryGrants> {
        HistoryGrants::time_invariant(&self.filter_facts(c, rs).await?, rs.len())
    }
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Ok((0..4096).collect())
    }
    async fn authorize_action_effects(
        &self,
        c: &AuthContext,
        _: &ActionSpec,
        old: &[FactRecord],
        new: &[FactChange],
    ) -> Result<()> {
        let handles = old
            .iter()
            .chain(new.iter().map(|x| &x.fact))
            .map(|x| x.handle.clone())
            .collect::<Vec<_>>();
        if c.principal.as_ref() == "editor"
            && self.filter_facts(c, &handles).await?.len() == handles.len() as u64
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    async fn authorize_receipt_read(&self, c: &AuthContext, k: &ActionReceiptKey) -> Result<()> {
        if c.principal == k.principal && c.namespace == k.namespace {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    async fn authorize_grammar(&self, c: &AuthContext, _: ConceptId) -> Result<()> {
        if c.principal.as_ref() == "editor" {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
}
struct Unused;
#[async_trait]
impl FederationProvider for Unused {
    async fn resolve_table_provider(&self, _: &VirtualMappingId) -> Result<TableHandle> {
        Err(Error::PermissionDenied)
    }
}
#[async_trait]
impl ActionRuntime for Unused {
    async fn invoke(&self, _: ActionInvocation, _: &AuthContext) -> Result<ActionOutcome> {
        Err(Error::PermissionDenied)
    }
}
fn row(i: u64, s: u64, pred: u32, o: EncodedValue) -> FactRecord {
    FactRecord {
        handle: FactHandle {
            id: id(i),
            tenant: TENANT,
            namespace: "papers".into(),
            kind: FactKind::Stated,
            trust: TrustTier::UserDirect,
            policy_tags: Arc::default(),
        },
        subject: node(s),
        predicate: p(pred),
        object: o,
        valid: ValidInterval::ALL,
        confidence: Confidence::ONE,
        props_ref: None,
    }
}
fn change(fact: FactRecord) -> FactChange {
    FactChange {
        kind: ChangeKind::Insert,
        fact,
    }
}
fn field(mut fact: FactRecord, text: &str) -> FieldChange {
    fact.handle.trust = TrustTier::ExternalUntrusted;
    FieldChange {
        fact,
        model_id: 1,
        format: FieldFormat::Text,
        value: Some(FieldValue::Text(text.into())),
    }
}
async fn open(path: &Path) -> (Arc<LocalStorage>, OntoBase, AuthContext) {
    open_with_model(path, corpus::definition(), None).await
}
async fn open_with_model(
    path: &Path,
    schema: ontobase_metamodel::OntologyDefinition,
    grant_rotation: Option<Arc<std::sync::atomic::AtomicU64>>,
) -> (Arc<LocalStorage>, OntoBase, AuthContext) {
    let (store, builder, ctx) = builder_with_model(path, schema, grant_rotation).await;
    (store, builder.build(), ctx)
}
async fn builder_with_model(
    path: &Path,
    schema: ontobase_metamodel::OntologyDefinition,
    grant_rotation: Option<Arc<std::sync::atomic::AtomicU64>>,
) -> (Arc<LocalStorage>, OntoBaseBuilder, AuthContext) {
    let store =
        Arc::new(LocalStorage::open(path, [p(2), p(3), p(4), p(20), p(21), p(22), p(23)]).unwrap());
    let branch = store.ensure_main(TENANT).unwrap();
    if store.read_manifest(&branch, None).await.unwrap().schema.0 == 0 {
        store.register_ontology(TENANT, &schema).unwrap();
        let mut next = store.read_manifest(&branch, None).await.unwrap();
        let expected_head = next.commit;
        next.schema = SchemaEpoch(schema.epoch);
        next.commit.0 += 1;
        store
            .commit_manifest(ManifestDelta {
                expected_head,
                next,
            })
            .await
            .unwrap();
    }
    let reasoner = Arc::new(
        ReasoningSession::open(
            store.clone(),
            store.clone(),
            branch.clone(),
            None,
            vec![],
            Default::default(),
            Default::default(),
        )
        .await
        .unwrap(),
    );
    let builder = OntoBaseBuilder {
        storage: store.clone(),
        catalog: store.clone(),
        security: Arc::new(Guard { grant_rotation }),
        reasoner,
        action_runtime: Arc::new(Unused),
        federation: Arc::new(Unused),
    };
    let head = store.read_manifest(&branch, None).await.unwrap();
    let ctx = AuthContext {
        snapshot: SnapshotView {
            branch,
            commit: head.commit,
            valid_at: Some(TimestampNs(10)),
        },
        principal: "editor".into(),
        namespace: "papers".into(),
        policy_tags: Default::default(),
    };
    (store, builder, ctx)
}
async fn write(host: &OntoBase, ctx: &mut AuthContext, rows: Vec<FactRecord>, media: MediaBatch) {
    let e = host
        .storage()
        .apply_multimodal(
            WriteBatch {
                changes: rows.into_iter().map(change).collect(),
                ..Default::default()
            },
            media,
            WriteOptions {
                branch: ctx.snapshot.branch.clone(),
                expected_head: Some(ctx.snapshot.commit),
            },
        )
        .await
        .unwrap();
    host.reasoner()
        .submit_committed(&ctx.snapshot.branch, e)
        .await
        .unwrap();
    ctx.snapshot.commit = e;
}
async fn seed(host: &OntoBase, ctx: &mut AuthContext) {
    let mut fields = vec![];
    let mut graph = vec![];
    for (i, s, content) in [
        (BODY, PASSAGE, "public"),
        (PRIVATE, 20, "secret"),
        (EXPIRED, 30, "expired"),
    ] {
        graph.push(row(100 + i, s, 1, EncodedValue::node(class(2))));
        let mut f = row(i, s, 4, EncodedValue::inline_text(content).unwrap());
        if i == EXPIRED {
            f.valid = ValidInterval::new(TimestampNs(0), Some(TimestampNs(10))).unwrap();
        }
        if i == PRIVATE {
            f.handle.policy_tags = Arc::new(["private".into()].into_iter().collect());
        }
        fields.push(field(f, content));
    }
    write(
        host,
        ctx,
        graph,
        MediaBatch {
            nodes: vec![],
            fields,
        },
    )
    .await;
}
fn policy() -> ExtractionPolicy {
    corpus::definition().extraction.unwrap().into()
}
fn request(key: &str, identity: &str) -> ExtractionRequest {
    ExtractionRequest {
        target_class: word(class(1)),
        passage: node(PASSAGE),
        body_fact: id(BODY),
        document: corpus::positive(identity).into_bytes(),
        query: String::new(),
        vector: None,
        idempotency_key: key.into(),
    }
}
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
}
fn physical(path: &Path) -> BTreeMap<String, (usize, String)> {
    let db = fjall::Database::builder(path).open().unwrap();
    [
        "CF_SPO",
        "CF_POS",
        "CF_OSP",
        "dictionary",
        "extraction-origins",
        "action-receipts",
        "action-fact-identities",
        "inference-v1",
        "change-journal-v1",
        "media-journal-v1",
        "manifests",
    ]
    .into_iter()
    .map(|name| {
        let partition = db
            .keyspace(name, fjall::KeyspaceCreateOptions::default)
            .unwrap();
        let mut h = blake3::Hasher::new();
        let mut n = 0;
        for row in partition.iter() {
            let (k, v) = row.into_inner().unwrap();
            for b in [k.as_ref(), v.as_ref()] {
                h.update(&(b.len() as u64).to_be_bytes());
                h.update(b);
            }
            n += 1;
        }
        (name.to_string(), (n, h.finalize().to_hex().to_string()))
    })
    .collect()
}
async fn cases(official: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let baseline;
    {
        let (_, host, mut ctx) = open(tmp.path()).await;
        seed(&host, &mut ctx).await;
        baseline = ctx.snapshot.commit;
    }
    let before = physical(tmp.path());
    let all = corpus::cases();
    assert_eq!(all.len(), 1000);
    let schema = corpus::definition().compile(Default::default()).unwrap();
    let mask = if official {
        Some(corpus::official_results(&schema, &all))
    } else {
        None
    };
    let mut categories = BTreeMap::<&str, usize>::new();
    let mut distinct = std::collections::BTreeSet::new();
    {
        let (_, host, ctx) = open(tmp.path()).await;
        let policy = policy();
        for (i, c) in all.iter().enumerate() {
            let mut auth = ctx.clone();
            let mut req = request(&c.id, "candidate");
            req.document = c.document.as_bytes().to_vec();
            req.target_class = c.target_class;
            match c.category {
                "source_version" if i % 2 == 0 => req.body_fact = id(9999),
                "source_version" => {
                    req.body_fact = id(EXPIRED);
                    req.passage = node(30);
                }
                "authorization" if i % 2 == 0 => {
                    req.body_fact = id(PRIVATE);
                    req.passage = node(20);
                }
                "authorization" => auth.snapshot.branch.tenant = TenantId(9),
                _ => {}
            }
            assert!(distinct.insert(&c.id));
            let accepted = mask.as_ref().map_or_else(
                || {
                    schema
                        .decode_extraction(c.target_class, &req.document)
                        .is_ok()
                },
                |m| m[&c.id],
            );
            let raw = host
                .extract(&auth, &policy, req.clone(), ctl())
                .await
                .expect_err(&c.id);
            if accepted {
                host.extract(&auth, &policy, req, ctl())
                    .await
                    .expect_err(&c.id);
            }
            *categories.entry(c.category).or_default() += 1;
            if official {
                println!(
                    "{}",
                    serde_json::json!({"case":c.id,"category":c.category,"grammar_admits":accepted,"raw_rejection":raw.to_string(),"grammar_route":if accepted{"host_rejected"}else{"decoder_rejected"}})
                );
            }
        }
        assert_eq!(categories.len(), 10);
        assert!(categories.values().all(|&n| n == 100));
    }
    assert_eq!(physical(tmp.path()), before);
    let (store, _, ctx) = open(tmp.path()).await;
    assert_eq!(ctx.snapshot.commit, baseline);
    let stated: Vec<_> = store
        .scan_spo(
            SpoRange {
                start: Bound::Unbounded,
                end: Bound::Unbounded,
            },
            ctx.snapshot.clone(),
        )
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(stated.len(), 3);
    assert!(store.inferred_facts(ctx.snapshot).await.unwrap().is_empty());
    println!(
        "CHK-08 unique=1000 categories=10 raw_rejected=1000 invalid_persisted=0 contaminated_commits=0 source_epoch={} restart_keyspaces_verified=11 official_llguidance={official}",
        baseline.0
    );
}
#[test]
fn chk08_raw_gate_and_restart() {
    runtime().block_on(cases(false))
}
#[test]
#[ignore = "requires pinned official LLGuidance token matcher"]
fn chk08_official_and_restart() {
    runtime().block_on(cases(true))
}
async fn fetch_rows(store: &dyn StorageBackend, ctx: &AuthContext) -> Vec<FactRecord> {
    store
        .scan_spo(
            SpoRange {
                start: Bound::Unbounded,
                end: Bound::Unbounded,
            },
            ctx.snapshot.clone(),
        )
        .await
        .unwrap()
        .map_ok(|c| c.fact)
        .try_collect()
        .await
        .unwrap()
}
async fn positive_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let model = corpus::definition();
    let policy = ExtractionPolicy::from(model.extraction.unwrap());
    let created;
    let prior_snapshot;
    {
        let (store, db, mut ctx) = open(tmp.path()).await;
        seed(&db, &mut ctx).await;
        let draft = request("fresh", "paper-one");
        created = db
            .extract(&ctx, &policy, draft.clone(), ctl())
            .await
            .unwrap();
        assert_eq!(created.disposition, ExtractionDisposition::Created);
        prior_snapshot = ctx.snapshot.clone();
        ctx.snapshot.commit = created.commit;
        let old = db.extract(&ctx, &policy, draft, ctl()).await.unwrap();
        assert_eq!(old, created);
        assert_eq!(
            db.extract(&ctx, &policy, request("fresh", "different"), ctl())
                .await
                .unwrap_err()
                .to_string(),
            Error::IdempotencyConflict.to_string()
        );
        let result = fetch_rows(&*store, &ctx).await;
        let facts = result
            .iter()
            .filter(|r| r.subject == created.subject)
            .collect::<Vec<_>>();
        assert_eq!(facts.len(), 2);
        for row in facts {
            assert_eq!(row.handle.trust, TrustTier::ExternalUntrusted);
            let lineage = result
                .iter()
                .filter(|link| link.subject == NodeId::Fact(row.handle.id))
                .collect::<Vec<_>>();
            assert_eq!(lineage.len(), 2);
            assert!(
                lineage
                    .iter()
                    .all(|link| link.handle.trust == TrustTier::ExternalUntrusted)
            );
            assert!(
                lineage.iter().any(|link| link.predicate == p(20)
                    && link.object == EncodedValue::node(node(PASSAGE)))
            );
            assert!(lineage.iter().any(|link| link.predicate == p(21)
                && link.object == EncodedValue::node(NodeId::Fact(id(BODY)))));
        }
        // Independent readable sources form a union. Removing original media
        // changes the current view without modifying the previous snapshot.
        let mut second = request("second-proof", "paper-one");
        second.passage = node(20);
        second.body_fact = id(PRIVATE);
        ctx.policy_tags.insert("private".into());
        let merged = db.extract(&ctx, &policy, second, ctl()).await.unwrap();
        assert_eq!(
            (merged.disposition, merged.subject),
            (ExtractionDisposition::Merged, created.subject)
        );
        ctx.snapshot.commit = merged.commit;
        let old_ctx = ctx.clone();
        let mut withdraw = field(
            row(
                BODY,
                PASSAGE,
                4,
                EncodedValue::inline_text("public").unwrap(),
            ),
            "public",
        );
        withdraw.value = None;
        write(
            &db,
            &mut ctx,
            vec![],
            MediaBatch {
                nodes: vec![],
                fields: vec![withdraw],
            },
        )
        .await;
        assert!(
            db.alias_facts(&ctx, created.subject)
                .await
                .unwrap()
                .iter()
                .any(|r| r.fact.predicate == p(2))
        );
        let mut low = ctx.clone();
        low.policy_tags.clear();
        assert!(
            db.alias_facts(&low, created.subject)
                .await
                .unwrap()
                .is_empty()
        );
        let mut past = old_ctx;
        past.policy_tags.clear();
        assert!(
            !db.alias_facts(&past, created.subject)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            db.extract(&past, &policy, request("fresh", "paper-one"), ctl())
                .await
                .is_err()
        );
        // Reinstate a distinct version of the public body. An old FactId is
        // still ineligible, positive review uses the new version.
        let fresh_id = 15;
        let mut public = request("pending", "alt-paper");
        public.body_fact = id(fresh_id);
        public.query = "astronomy".into();
        let target = node(90);
        let types = row(600, 90, 1, EncodedValue::node(class(1)));
        let name = row(601, 90, 2, EncodedValue::inline_text("another").unwrap());
        write(
            &db,
            &mut ctx,
            vec![types, name],
            MediaBatch {
                nodes: vec![],
                fields: vec![
                    field(
                        row(
                            fresh_id,
                            PASSAGE,
                            4,
                            EncodedValue::inline_text("public").unwrap(),
                        ),
                        "public",
                    ),
                    field(
                        row(602, 90, 5, EncodedValue::inline_text("cosmos").unwrap()),
                        "astronomy",
                    ),
                ],
            },
        )
        .await;
        let pending = db.extract(&ctx, &policy, public, ctl()).await.unwrap();
        assert_eq!(pending.disposition, ExtractionDisposition::Pending);
        ctx.snapshot.commit = pending.commit;
        let pending_rows = fetch_rows(&*store, &ctx).await;
        assert!(pending_rows.iter().any(|f| f.subject == pending.subject
            && f.predicate == p(22)
            && f.object == EncodedValue::node(target)));
        assert!(
            !pending_rows
                .iter()
                .any(|f| f.subject == pending.subject && f.predicate == p(3))
        );
        ctx.snapshot.commit = db
            .review_extraction(
                &ctx,
                &policy,
                pending.subject,
                target,
                true,
                "accept",
                ctl(),
            )
            .await
            .unwrap();
        assert!(
            fetch_rows(&*store, &ctx)
                .await
                .iter()
                .any(|r| r.subject == pending.subject && r.predicate == p(3))
        );
        ctx.snapshot.commit = db
            .review_extraction(
                &ctx,
                &policy,
                pending.subject,
                target,
                false,
                "withdraw",
                ctl(),
            )
            .await
            .unwrap();
        assert!(
            !fetch_rows(&*store, &ctx)
                .await
                .iter()
                .any(|r| r.subject == pending.subject && r.predicate == p(3))
        );
        let person = node(91);
        let mut secret_type = row(610, 91, 1, EncodedValue::node(class(3)));
        secret_type.handle.policy_tags = Arc::new(["private".into()].into_iter().collect());
        write(
            &db,
            &mut ctx,
            vec![
                secret_type,
                row(611, 91, 2, EncodedValue::inline_text("ambig").unwrap()),
            ],
            MediaBatch::default(),
        )
        .await;
        let mut clash = request("conflict", "ambig");
        clash.body_fact = id(fresh_id);
        let conflict = db.extract(&ctx, &policy, clash, ctl()).await.unwrap();
        assert_eq!(conflict.disposition, ExtractionDisposition::Conflict);
        ctx.snapshot.commit = conflict.commit;
        let mut public = ctx.clone();
        public.policy_tags.clear();
        assert!(db.system_conflicts(&public).await.unwrap().iter().all(|c|!matches!(c,SystemConflict::Extraction{diagnostic,..} if *diagnostic==conflict.subject)));
        assert!(
            db.alias_facts(&public, conflict.subject)
                .await
                .unwrap()
                .is_empty()
        );
        let views = db.system_conflicts(&ctx).await.unwrap();
        assert!(views.iter().any(|c|matches!(c,SystemConflict::Extraction{diagnostic,target,..} if *diagnostic==conflict.subject && *target==person)));
        assert!(
            !fetch_rows(&*store, &ctx)
                .await
                .iter()
                .any(|r| r.subject == conflict.subject && r.predicate == p(1))
        );
    }
    let (store, db, ctx) = open(tmp.path()).await;
    let mut before = ctx.clone();
    before.snapshot = prior_snapshot;
    assert!(
        !fetch_rows(&*store, &before)
            .await
            .iter()
            .any(|r| r.subject == created.subject)
    );
    let mut first = ctx.clone();
    first.snapshot.commit = created.commit;
    assert!(
        db.alias_facts(&first, created.subject)
            .await
            .unwrap()
            .iter()
            .any(|r| r.fact.predicate == p(2))
    );
    println!(
        "CHK-08 positive fresh/authorized merge/pending/approved/withdrawn/quarantined/replayed/reopened; tainted=100% traceable=100% historic_source={}",
        created.commit.0
    );
}
#[test]
fn extraction_positive_controls_and_independent_source_revocation() {
    runtime().block_on(positive_paths())
}

#[test]
fn hidden_identity_has_no_effect_and_stale_batches_leave_no_vocabulary() {
    runtime().block_on(async {
        let mut outcomes = vec![];
        for hidden in ["hermes", "zephyr"] {
            let dir = tempfile::tempdir().unwrap();
            let (store, db, mut ctx) = open(dir.path()).await;
            seed(&db, &mut ctx).await;
            let mut label = row(90, 90, 2, EncodedValue::inline_text(hidden).unwrap());
            let mut typ = row(91, 90, 1, EncodedValue::node(class(1)));
            let private: PolicyTagSet = ["private".into()].into_iter().collect();
            label.handle.policy_tags = Arc::new(private.clone());
            typ.handle.policy_tags = Arc::new(private);
            write(&db, &mut ctx, vec![label, typ], MediaBatch::default()).await;
            let pinned = ctx.clone();
            let good = db
                .extract_configured(&ctx, request("identical", "hermes"), ctl())
                .await
                .unwrap();
            assert_eq!(good.disposition, ExtractionDisposition::Created);
            ctx.snapshot.commit = good.commit;
            outcomes.push(good);
            let stale = request("losing writer", "never-publish-this-long-identity");
            assert!(matches!(
                db.extract_configured(&pinned, stale, ctl()).await,
                Err(Error::Conflict { .. })
            ));
            assert!(
                store
                    .lookup_text_id(&ctx.snapshot.branch, "never-publish-this-long-identity")
                    .await
                    .unwrap()
                    .is_none()
            );
            let control = ctl();
            control.cancel();
            assert!(matches!(
                db.extract_configured(&ctx, request("stopped", "cancelled-long-identity"), control)
                    .await,
                Err(Error::Cancelled { .. })
            ));
            assert!(
                store
                    .lookup_text_id(&ctx.snapshot.branch, "cancelled-long-identity")
                    .await
                    .unwrap()
                    .is_none()
            );
            let mut next = corpus::definition();
            next.epoch += 1;
            let version = store.branch_version(&ctx.snapshot.branch).await.unwrap();
            assert!(matches!(
                store
                    .publish_schema(&version, Bytes::from(next.to_bytes().unwrap()))
                    .await,
                Err(Error::Unsupported { .. })
            ));
            assert_eq!(
                store
                    .read_manifest(&ctx.snapshot.branch, None)
                    .await
                    .unwrap()
                    .commit,
                good.commit
            );
        }
        assert_eq!(outcomes[0], outcomes[1]);
    });
}
