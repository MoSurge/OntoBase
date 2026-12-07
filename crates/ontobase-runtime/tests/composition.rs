//! A downstream application can supply six independent plugins using only the public API.
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_executor::block_on;
use ontobase_runtime::{OntoBase, OntoBaseBuilder};
use ontobase_traits::*;

#[derive(Default)]
struct Storage(Option<Arc<dyn ProtectedEvidenceV1>>);

#[async_trait]
impl StorageBackend for Storage {
    fn protected_evidence_v1(&self) -> Result<&dyn ProtectedEvidenceV1> {
        self.0.as_deref().ok_or(Error::Unsupported {
            operation: "protected evidence v1",
        })
    }

    async fn apply_batch(&self, _: WriteBatch, opts: WriteOptions) -> Result<CommitEpoch> {
        assert_eq!(opts.branch.name.as_ref(), "main");
        Ok(CommitEpoch(42))
    }

    async fn scan_spo(&self, _: SpoRange, _: SnapshotView) -> Result<FactStream> {
        panic!("unexpected SPO scan in plugin dispatch test")
    }

    async fn scan_pos(&self, range: PosRange, _: SnapshotView) -> Result<FactStream> {
        Err(Error::PosIndexDisabled {
            predicate: range.predicate,
        })
    }

    async fn scan_osp(&self, _: OspRange, _: SnapshotView) -> Result<FactStream> {
        panic!("unexpected OSP scan in plugin dispatch test")
    }

    async fn read_property(
        &self,
        _: PropsRef,
        _: PredId,
        _: SnapshotView,
    ) -> Result<Option<Bytes>> {
        panic!("unexpected property lookup in plugin dispatch test")
    }

    async fn intern_text(&self, _: &BranchName, _: &str) -> Result<u64> {
        panic!("unexpected dictionary insertion in plugin dispatch test")
    }

    async fn resolve_text(&self, _: &BranchName, _: u64) -> Result<String> {
        panic!("unexpected dictionary lookup in plugin dispatch test")
    }

    async fn open_segment(&self, seg_id: SegmentId) -> Result<Arc<UnifiedSegment>> {
        Ok(Arc::new(UnifiedSegment {
            id: seg_id,
            node_count: 0,
            contents: Bytes::new(),
        }))
    }

    async fn l0_delta_overlay(&self, snapshot: SnapshotView) -> Result<Arc<DeltaAdjacencyView>> {
        Ok(Arc::new(DeltaAdjacencyView {
            snapshot,
            changes: Arc::from([]),
        }))
    }
}

struct Catalog;

#[async_trait]
impl CatalogControlPlane for Catalog {
    async fn read_manifest(
        &self,
        _: &BranchName,
        _: Option<CommitEpoch>,
    ) -> Result<SemanticSnapshot> {
        panic!("unexpected manifest read in plugin dispatch test")
    }
    fn current_tbox(&self, tenant: TenantId, branch: &BranchName) -> Result<Arc<ImmutableTBox>> {
        if tenant != branch.tenant {
            return Err(Error::PermissionDenied);
        }
        Ok(Arc::new(ImmutableTBox {
            epoch: SchemaEpoch(7),
            concepts: Arc::from([]),
            predicates: Arc::from([]),
        }))
    }

    async fn commit_manifest(&self, delta: ManifestDelta) -> Result<SemanticSnapshot> {
        Ok(delta.next)
    }

    async fn create_branch(&self, _: &BranchName, _: &BranchName) -> Result<BranchMeta> {
        panic!("unexpected branch creation in plugin dispatch test")
    }
}

struct Reasoner;

#[async_trait]
impl ReasoningScheduler for Reasoner {
    async fn submit_delta(&self, _: CommitEpoch, _: FactDeltaBatch) -> Result<()> {
        Ok(())
    }

    async fn wait_entailed(&self, target_epoch: CommitEpoch, _: Duration) -> Result<CommitEpoch> {
        assert_eq!(target_epoch, CommitEpoch(42));
        Ok(target_epoch)
    }

    async fn explain_fact(&self, fact_id: FactId, _: bool) -> Result<DerivationProofDag> {
        Ok(DerivationProofDag {
            root: fact_id,
            derivations: vec![],
            exact_probability: None,
        })
    }
}

#[derive(Default)]
struct Security {
    /// The fixture represents each complete proof by its stated leaves.
    proofs: HashMap<FactId, Vec<Vec<FactHandle>>>,
    evaluations: AtomicUsize,
    rdf_scope: bool,
}

#[async_trait]
impl SecurityEvaluator for Security {
    async fn authorize_rdf_scope(&self, _: &AuthContext) -> Result<()> {
        if self.rdf_scope {
            Ok(())
        } else {
            Err(Error::Unsupported {
                operation: "RDF authorization scope",
            })
        }
    }
    async fn filter_facts(
        &self,
        ctx: &AuthContext,
        candidates: &[FactHandle],
    ) -> Result<RoaringBitmap> {
        let authorized = |fact: &FactHandle| {
            fact.tenant == ctx.snapshot.branch.tenant
                && fact.namespace == ctx.namespace
                && fact.policy_tags.is_subset(&ctx.policy_tags)
        };
        let mut allowed = RoaringBitmap::new();
        for (i, fact) in candidates.iter().enumerate() {
            let proof_visible = fact.kind == FactKind::Stated
                || self.proofs.get(&fact.id).is_some_and(|proofs| {
                    proofs
                        .iter()
                        .any(|premises| premises.iter().all(authorized))
                });
            if authorized(fact) && proof_visible {
                allowed.insert(u32::try_from(i).expect("small fixture"));
            }
        }
        Ok(allowed)
    }

    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Ok(RoaringBitmap::new())
    }

    fn evaluate_action_escalation(&self, action: &ActionSpec, _: TrustTier) -> ActionGateDecision {
        self.evaluations.fetch_add(1, Ordering::Relaxed);
        if action.name.as_ref() == "restricted" {
            ActionGateDecision::Deny
        } else {
            // Deliberately permissive: the engine must still enforce the mandatory floor.
            ActionGateDecision::Allow
        }
    }
}

#[derive(Default)]
struct Actions(AtomicUsize);

#[async_trait]
impl ActionRuntime for Actions {
    async fn invoke(&self, req: ActionInvocation, _: &AuthContext) -> Result<ActionOutcome> {
        assert_eq!(req.idempotency_key(), "request-42");
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(ActionOutcome::Completed(req.into_input()))
    }
}

struct Federation;

#[async_trait]
impl FederationProvider for Federation {
    async fn resolve_table_provider(&self, mapping: &VirtualMappingId) -> Result<TableHandle> {
        Ok(TableHandle {
            mapping: mapping.clone(),
            provider: "mock".into(),
            resource: "orders".into(),
            columns: Arc::from([ColumnMeta {
                name: "total".into(),
                value_type: ValueType::Decimal128 {
                    scale: DecimalScale::default(),
                },
                nullable: false,
            }]),
        })
    }
}

fn runtime(security: Arc<Security>, actions: Arc<Actions>) -> OntoBase {
    OntoBaseBuilder {
        storage: Arc::new(Storage::default()),
        catalog: Arc::new(Catalog),
        reasoner: Arc::new(Reasoner),
        security,
        action_runtime: actions,
        federation: Arc::new(Federation),
    }
    .build()
}

#[test]
fn v01_downstream_enums_and_literal_shapes_remain_usable_with_legacy_plugins() {
    use ontobase_metamodel::GrammarFormat as Grammar;
    let describe = |f: FieldFormat| match f {
        FieldFormat::Text => "text",
        FieldFormat::Dense {
            metric: VectorMetric::SquaredL2,
            ..
        } => "l2",
    };
    let describe_value = |v: FieldValue| match v {
        FieldValue::Text(_) => "text",
        FieldValue::Dense(_) => "dense",
    };
    let dialect = |f: Grammar| match f {
        Grammar::JsonSchema => "schema",
        Grammar::XGrammar => "grammar",
    };
    assert_eq!(
        (
            describe(FieldFormat::Text),
            describe_value(FieldValue::Text("x".into())),
            dialect(Grammar::XGrammar)
        ),
        ("text", "text", "grammar")
    );
    let old_unit = ActionOutcome::ApprovalRequired;
    block_on(async {
        let ctx = context();
        let runtime = runtime(Arc::default(), Arc::default());
        let control = || ActionControl::new(Duration::from_secs(1));
        let old = Actions::default();
        assert_eq!(
            old.request_approval(
                action("update", TrustTier::ExternalUntrusted),
                &ctx,
                control()
            )
            .await
            .unwrap(),
            old_unit
        );
        let decision = ApprovalAuthority::default().attest("example".into(), ctx.clone());
        assert!(matches!(
            runtime.resume_approved(&decision, &ctx, control()).await,
            Err(Error::Unsupported { .. })
        ));
        assert!(matches!(
            runtime.catalog().branch_version(&ctx.snapshot.branch).await,
            Err(Error::Unsupported { .. })
        ));
        let options = WriteOptions {
            branch: ctx.snapshot.branch.clone(),
            expected_head: Some(ctx.snapshot.commit),
        };
        assert_eq!(
            runtime
                .storage()
                .apply_multimodal_v2(
                    WriteBatch::default(),
                    media_v2::MediaBatch::default(),
                    options
                )
                .await
                .unwrap(),
            CommitEpoch(42)
        );
    });
}

fn context() -> AuthContext {
    AuthContext {
        snapshot: SnapshotView {
            branch: BranchName {
                tenant: TenantId(1),
                name: "main".into(),
            },
            commit: CommitEpoch(42),
            valid_at: Some(TimestampNs(10)),
        },
        principal: "reader".into(),
        namespace: "sales".into(),
        policy_tags: PolicyTagSet::new(),
    }
}

fn action(name: &str, taint: TrustTier) -> ActionInvocation {
    ActionInvocation::new(
        ActionSpec {
            name: name.into(),
            risk: ActionRisk::AutoCommit,
        },
        "request-42".into(),
        Arc::from([42]),
        TrustTier::UserDirect,
        [taint],
    )
}

#[test]
fn six_injected_plugins_serve_the_public_runtime() {
    block_on(async {
        let security = Arc::new(Security::default());
        let actions = Arc::new(Actions::default());
        let engine = runtime(security.clone(), actions.clone());
        let ctx = context();
        let branch = &ctx.snapshot.branch;
        let options = WriteOptions {
            branch: branch.clone(),
            expected_head: None,
        };
        let committed = engine
            .storage()
            .apply_batch(WriteBatch::default(), options)
            .await
            .unwrap();
        assert_eq!(committed, CommitEpoch(42));
        for valid_at in [ctx.snapshot.valid_at, None] {
            let view = SnapshotView {
                valid_at,
                ..ctx.snapshot.clone()
            };
            let overlay = engine
                .storage()
                .l0_delta_overlay(view.clone())
                .await
                .unwrap();
            assert_eq!(overlay.snapshot, view);
        }
        assert_eq!(
            engine
                .catalog()
                .current_tbox(branch.tenant, branch)
                .unwrap()
                .epoch,
            SchemaEpoch(7)
        );
        assert_eq!(
            engine
                .reasoner()
                .wait_entailed(committed, Duration::from_secs(1))
                .await
                .unwrap(),
            committed
        );
        let table = engine
            .federation()
            .resolve_table_provider(&VirtualMappingId("m".into()))
            .await
            .unwrap();
        assert_eq!(table.resource.as_ref(), "orders");
        assert_eq!(table.columns[0].name.as_ref(), "total");
        assert_eq!(
            engine
                .invoke(action("update", TrustTier::SystemVerified), &ctx)
                .await
                .unwrap(),
            ActionOutcome::Completed(Arc::from([42]))
        );
        assert_eq!(security.evaluations.load(Ordering::Relaxed), 1);
        assert_eq!(actions.0.load(Ordering::Relaxed), 1);
    });
}

/// Replacement plugin that can serve the v1 handshake and all empty probes.
/// A real snapshot lookup can still refuse an individual evidence operation.
struct Group {
    missing: Option<&'static str>,
    read_ids: AtomicUsize,
}

#[tokio::test(flavor = "current_thread")]
async fn v03_query_entry_requires_evidence_even_on_an_empty_legacy_store() {
    let engine = runtime(
        Arc::new(Security {
            rdf_scope: true,
            ..Default::default()
        }),
        Arc::new(Actions::default()),
    )
    .query_engine(Default::default())
    .unwrap();
    let ctx = context();
    for view in [GovernanceView::Global, GovernanceView::AuthorizedDomain] {
        assert!(matches!(
            engine
                .open_rdf_with_view(ctx.clone(), Default::default(), view)
                .await,
            Err(Error::Unsupported {
                operation: "protected evidence v1"
            })
        ));
    }
    let graph = ontobase_segment::graph::GraphBudget {
        max_segments: 1,
        max_edges: 8,
        max_nodes: 8,
    };
    assert!(matches!(
        engine
            .open_with_view(
                ctx,
                EntailmentRead::ReadMyWrites,
                graph,
                Default::default(),
                GovernanceView::AuthorizedDomain
            )
            .await,
        Err(Error::Unsupported {
            operation: "protected evidence v1"
        })
    ));
}

impl Group {
    fn read(&self, operation: &'static str, ids: &[FactId]) -> Result<()> {
        self.read_ids.fetch_add(ids.len(), Ordering::Relaxed);
        if !ids.is_empty() && self.missing == Some(operation) {
            return Err(Error::Unsupported { operation });
        }
        Ok(())
    }
}

#[async_trait]
impl ProtectedEvidenceV1 for Group {
    async fn lineage(
        &self,
        _: &SnapshotView,
        ids: &[FactId],
    ) -> Result<Vec<Vec<ExtractionSupport>>> {
        self.read("lineage", ids)?;
        Ok(vec![vec![]; ids.len()])
    }
    async fn descriptors(&self, _: &SnapshotView, ids: &[FactId]) -> Result<Vec<Option<Bytes>>> {
        self.read("descriptors", ids)?;
        Ok(vec![None; ids.len()])
    }
    async fn witnesses(&self, _: &SnapshotView, ids: &[FactId]) -> Result<Vec<FactRecord>> {
        self.read("witnesses", ids)?;
        Ok(Vec::new())
    }
}

#[test]
fn partial_protected_evidence_never_falls_back_to_legacy_empty_rows() {
    block_on(async {
        let ctx = context();
        let id = FactId::new(ctx.snapshot.branch.tenant.0, 10).unwrap();
        let fact = FactHandle {
            id,
            tenant: ctx.snapshot.branch.tenant,
            namespace: ctx.namespace.clone(),
            kind: FactKind::Stated,
            trust: TrustTier::ExternalUntrusted,
            policy_tags: Arc::default(),
        };
        let legacy = Storage::default();
        // Moving the old default calls to a separate worker preserves the
        // same legal values as a complete backend with no stored roots.
        let empty = std::thread::scope(|threads| {
            threads
                .spawn(|| {
                    block_on(async {
                        (
                            legacy
                                .extraction_supports(&ctx.snapshot, &[id])
                                .await
                                .unwrap(),
                            legacy
                                .memory_descriptors(&ctx.snapshot, &[id])
                                .await
                                .unwrap(),
                        )
                    })
                })
                .join()
                .unwrap()
        });
        assert!(empty.0[0].is_empty());
        assert_eq!(empty.1, [None]);
        assert!(matches!(
            legacy.protected_evidence_v1(),
            Err(Error::Unsupported { .. })
        ));
        for missing in [
            Some("lineage"),
            Some("descriptors"),
            Some("witnesses"),
            None,
        ] {
            let group = Arc::new(Group {
                missing,
                read_ids: AtomicUsize::new(0),
            });
            let storage = Arc::new(Storage(Some(group.clone())));
            let host = OntoBaseBuilder {
                storage: storage.clone(),
                catalog: Arc::new(Catalog),
                reasoner: Arc::new(Reasoner),
                security: Arc::new(Security::default()),
                action_runtime: Arc::new(Actions::default()),
                federation: Arc::new(Federation),
            }
            .build();
            storage
                .protected_evidence_v1()
                .unwrap()
                .check_snapshot(&ctx.snapshot)
                .await
                .unwrap();
            let checked = host
                .storage()
                .protected_evidence_v1()
                .unwrap()
                .check_ids(&ctx.snapshot, &[id])
                .await;
            let visible = host
                .protected_security()
                .filter_facts(&ctx, std::slice::from_ref(&fact))
                .await;
            if let Some(expected) = missing {
                assert!(
                    matches!(checked, Err(Error::Unsupported { operation }) if operation == expected)
                );
                assert!(
                    matches!(visible, Err(Error::Unsupported { operation }) if operation == expected)
                );
            } else {
                checked.unwrap();
                assert_eq!(visible.unwrap().iter().collect::<Vec<_>>(), [0]);
            }
            assert!(group.read_ids.load(Ordering::Relaxed) > 0);
        }
    });
}

#[test]
fn taint_or_policy_blocks_execution_before_any_side_effect() {
    block_on(async {
        let actions = Arc::new(Actions::default());
        let security = Arc::new(Security::default());
        let engine = runtime(security.clone(), actions.clone());
        let ctx = context();
        assert_eq!(
            engine
                .invoke(action("update", TrustTier::ExternalUntrusted), &ctx)
                .await
                .unwrap(),
            ActionOutcome::ApprovalRequired
        );
        assert!(matches!(
            engine
                .invoke(action("restricted", TrustTier::UserDirect), &ctx)
                .await,
            Err(Error::PermissionDenied)
        ));
        assert_eq!(security.evaluations.load(Ordering::Relaxed), 2);
        assert_eq!(actions.0.load(Ordering::Relaxed), 0);
    });
}

#[test]
fn inferred_candidate_requires_at_least_one_fully_visible_proof() {
    block_on(async {
        let ctx = context();
        let handle = |seq, kind, tags| FactHandle {
            id: FactId::new(1, seq).unwrap(),
            tenant: ctx.snapshot.branch.tenant,
            namespace: ctx.namespace.clone(),
            kind,
            trust: TrustTier::SystemVerified,
            policy_tags: Arc::new(tags),
        };
        let visible = handle(1, FactKind::Stated, PolicyTagSet::new());
        let hidden = handle(
            2,
            FactKind::Stated,
            PolicyTagSet::from(["restricted".into()]),
        );
        let restricted_inference = handle(3, FactKind::Inferred, PolicyTagSet::new());
        let visible_inference = handle(4, FactKind::Inferred, PolicyTagSet::new());
        let partial_proof = vec![visible.clone(), hidden.clone()];
        let security = Security {
            proofs: HashMap::from([
                (restricted_inference.id, vec![partial_proof.clone()]),
                (
                    visible_inference.id,
                    vec![partial_proof, vec![visible.clone()]],
                ),
            ]),
            ..Security::default()
        };
        let engine = runtime(Arc::new(security), Arc::new(Actions::default()));
        let candidates = [visible, hidden, restricted_inference, visible_inference];
        let allowed = engine
            .security()
            .filter_facts(&ctx, &candidates)
            .await
            .unwrap();
        assert_eq!(allowed.iter().collect::<Vec<_>>(), [0, 3]);
    });
}

#[derive(Default)]
struct ScopedReasoner(AtomicUsize);

#[async_trait]
impl ReasoningScheduler for ScopedReasoner {
    async fn submit_committed(&self, branch: &BranchName, epoch: CommitEpoch) -> Result<()> {
        assert_eq!(branch, &context().snapshot.branch);
        assert_eq!(epoch, CommitEpoch(42));
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    async fn submit_delta(&self, _: CommitEpoch, _: FactDeltaBatch) -> Result<()> {
        panic!("a scoped notification obtains the committed journal from storage")
    }
    async fn wait_entailed(&self, _: CommitEpoch, _: Duration) -> Result<CommitEpoch> {
        panic!("unexpected wait")
    }
    async fn explain_fact(&self, _: FactId, _: bool) -> Result<DerivationProofDag> {
        panic!("unexpected explanation")
    }
}

#[test]
fn apply_and_entail_notifies_the_branch_or_returns_the_committed_epoch_for_retry() {
    block_on(async {
        let legacy = runtime(Default::default(), Default::default());
        let scheduler = Arc::new(ScopedReasoner::default());
        let modern = OntoBaseBuilder {
            storage: Arc::new(Storage::default()),
            catalog: Arc::new(Catalog),
            reasoner: scheduler.clone(),
            security: Arc::new(Security::default()),
            action_runtime: Arc::new(Actions::default()),
            federation: Arc::new(Federation),
        }
        .build();
        let options = || WriteOptions {
            branch: context().snapshot.branch,
            expected_head: None,
        };
        let published = modern
            .apply_and_entail(WriteBatch::default(), options())
            .await
            .unwrap();
        assert_eq!(published.source, CommitEpoch(42));
        published.entailment.unwrap();
        assert_eq!(scheduler.0.load(Ordering::Relaxed), 1);
        let pending = legacy
            .apply_and_entail(WriteBatch::default(), options())
            .await
            .unwrap();
        assert_eq!(pending.source, CommitEpoch(42));
        assert!(matches!(
            pending.entailment,
            Err(Error::Unsupported {
                operation: "branch-scoped entailment"
            })
        ));
    });
}

#[test]
fn original_six_plugin_implementations_fail_closed_on_new_catalog_and_transfer_operations() {
    block_on(async {
        let host = runtime(Default::default(), Default::default());
        let ctx = context();
        let version = BranchVersion {
            branch: ctx.snapshot.branch.clone(),
            generation: 1,
            head: ctx.snapshot.commit,
            schema: SchemaEpoch(1),
        };
        assert!(matches!(
            host.list_branches(&ctx, None, 1).await,
            Err(Error::PermissionDenied) | Err(Error::Unsupported { .. })
        ));
        assert!(matches!(
            host.catalog().branch_version(&version.branch).await,
            Err(Error::Unsupported { .. })
        ));
        assert!(matches!(
            host.catalog().delete_branch(&version).await,
            Err(Error::Unsupported { .. })
        ));
        assert!(matches!(
            host.catalog().publish_schema(&version, Bytes::new()).await,
            Err(Error::Unsupported { .. })
        ));
        assert!(matches!(
            host.storage()
                .acquire_write_lease(&version, Duration::from_secs(1))
                .await,
            Err(Error::Unsupported { .. })
        ));
        assert!(matches!(
            host.storage()
                .export_bundle(
                    &version,
                    BundleLimits {
                        max_objects: 1,
                        max_bytes: 1,
                        max_chunk_bytes: 1
                    }
                )
                .await,
            Err(Error::Unsupported { .. })
        ));
        host.catalog()
            .warmup(&WarmupHint {
                view: version,
                max_segments: 0,
                max_bytes: 0,
            })
            .await
            .unwrap();
    })
}
