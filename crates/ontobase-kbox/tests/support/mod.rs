use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_kbox::{CandidateEffect, KBox, KBoxLimits, encode_candidate};
use ontobase_metamodel::{
    ActionContract, Datatype, NodeShape, OntologyDefinition, PathStep, Property, PropertyShape,
    Risk,
};
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub const ECHO: &[u8] = include_bytes!("../fixtures/echo.wasm");
pub const TENANT: TenantId = TenantId(7);
pub fn node(i: u64) -> NodeId {
    NodeId::Entity(EntityId::new(TENANT.0, i).unwrap())
}
pub fn effect(id: u64, p: u32, object: EncodedValue) -> CandidateEffect {
    CandidateEffect {
        kind: ChangeKind::Insert,
        id: FactId::new(TENANT.0, id).unwrap(),
        subject: node(1),
        predicate: PredId::new(p),
        object,
        valid: ValidInterval::ALL,
    }
}
pub fn fact(effect: CandidateEffect, trust: TrustTier) -> FactChange {
    FactChange {
        kind: effect.kind,
        fact: FactRecord {
            handle: FactHandle {
                id: effect.id,
                kind: FactKind::Stated,
                tenant: TENANT,
                namespace: "orders".into(),
                policy_tags: Arc::default(),
                trust,
            },
            subject: effect.subject,
            predicate: effect.predicate,
            object: effect.object,
            valid: effect.valid,
            confidence: Confidence::ONE,
            props_ref: None,
        },
    }
}
#[derive(Default)]
pub struct Policy {
    pub deny_writes: AtomicBool,
    pub deny_receipts: AtomicBool,
}
#[async_trait]
impl SecurityEvaluator for Policy {
    async fn authorize_approval(
        &self,
        officer: &AuthContext,
        requester: &AuthContext,
        _: &ActionSpec,
    ) -> Result<()> {
        if officer.principal.as_ref() == "approval-officer"
            && officer.namespace == requester.namespace
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    async fn authorize_receipt_read(
        &self,
        ctx: &AuthContext,
        key: &ActionReceiptKey,
    ) -> Result<()> {
        if !self.deny_receipts.load(Ordering::Acquire)
            && ctx.principal == key.principal
            && ctx.namespace == key.namespace
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Ok((0..1024).collect())
    }
    async fn filter_facts(&self, ctx: &AuthContext, rows: &[FactHandle]) -> Result<RoaringBitmap> {
        Ok(rows
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                (f.namespace == ctx.namespace && f.policy_tags.is_subset(&ctx.policy_tags))
                    .then_some(i as u32)
            })
            .collect())
    }
    async fn authorize_action_effects(
        &self,
        ctx: &AuthContext,
        _: &ActionSpec,
        previous: &[FactRecord],
        proposed: &[FactChange],
    ) -> Result<()> {
        if !self.deny_writes.load(Ordering::Acquire)
            && ctx.principal.as_ref() == "operator"
            && previous
                .iter()
                .all(|f| f.handle.policy_tags.is_subset(&ctx.policy_tags))
            && proposed
                .iter()
                .all(|c| c.fact.predicate.get() == 2 && c.fact.handle.namespace == ctx.namespace)
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    fn evaluate_action_escalation(&self, _: &ActionSpec, _: TrustTier) -> ActionGateDecision {
        ActionGateDecision::Allow
    }
}

pub struct Fixture {
    pub policy: Arc<Policy>,
    pub kbox: Arc<KBox>,
    pub db: Arc<LocalStorage>,
    pub ctx: AuthContext,
    _dir: tempfile::TempDir,
}
impl Fixture {
    pub fn new(
        limits: KBoxLimits,
        contract: &[(&str, Option<&[u8]>, Risk, bool)],
        trust: TrustTier,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let branch = db.ensure_main(TENANT).unwrap();
        let policy = Arc::new(Policy::default());
        let kbox = Arc::new(KBox::new(db.clone(), db.clone(), policy.clone(), limits).unwrap());
        let class = ConceptId::new(7, 1).unwrap();
        let class_word = u64::from_be_bytes(class.to_be_bytes());
        let mut model = OntologyDefinition::new(1, 1);
        model.tbox.classes.insert(class_word, "Order".into());
        for (id, name) in [(2, "units"), (3, "approval")] {
            model.tbox.predicates.insert(
                id,
                Property {
                    name: name.into(),
                    datatype: Datatype::Int64,
                    domain: None,
                    range: None,
                },
            );
        }
        // Regular SHACL constrains committed rows. A second shape is also
        // invoked explicitly by one action on an otherwise untargeted focus.
        model.cbox.shapes.push(NodeShape {
            id: "units-range".into(),
            target_classes: vec![class_word],
            properties: vec![PropertyShape {
                path: vec![PathStep::Forward(2)],
                max_count: Some(1),
                ..Default::default()
            }],
            ..Default::default()
        });
        model.cbox.shapes.push(NodeShape {
            id: "needs-approval".into(),
            target_nodes: vec![u64::from_be_bytes(node(99).to_be_bytes())],
            properties: vec![PropertyShape {
                path: vec![PathStep::Forward(3)],
                min_count: Some(1),
                max_count: Some(1),
                ..Default::default()
            }],
            ..Default::default()
        });
        for (name, module, risk, precondition) in contract {
            model.actions.push(ActionContract {
                name: (*name).into(),
                input_class: class_word,
                preconditions: if *precondition {
                    vec!["needs-approval".into()]
                } else {
                    Vec::new()
                },
                risk: risk.clone(),
                wire: None,
                module_digest: module.map(|b| kbox.install_module(b).unwrap()),
            });
        }
        db.register_ontology(TENANT, &model).unwrap();
        let commit = block_on(async {
            let mut next = db.read_manifest(&branch, None).await.unwrap();
            let expected_head = next.commit;
            next.commit.0 += 1;
            next.schema = SchemaEpoch(1);
            db.commit_manifest(ManifestDelta {
                expected_head,
                next,
            })
            .await
            .unwrap();
            db.apply_batch(
                WriteBatch {
                    changes: vec![fact(
                        effect(1, 1, EncodedValue::node(NodeId::Concept(class))),
                        trust,
                    )],
                    ..Default::default()
                },
                WriteOptions {
                    branch: branch.clone(),
                    expected_head: None,
                },
            )
            .await
            .unwrap()
        });
        Self {
            kbox,
            policy,
            db,
            ctx: AuthContext {
                snapshot: SnapshotView {
                    branch,
                    commit,
                    valid_at: Some(TimestampNs(2)),
                },
                principal: "operator".into(),
                namespace: "orders".into(),
                policy_tags: PolicyTagSet::new(),
            },
            _dir: dir,
        }
    }
    pub fn head(&self) -> CommitEpoch {
        block_on(self.db.read_manifest(&self.ctx.snapshot.branch, None))
            .unwrap()
            .commit
    }
}

pub fn request(
    name: &str,
    key: &str,
    receipt: &[u8],
    effects: &[CandidateEffect],
) -> ActionInvocation {
    let mut input = node(1).to_be_bytes().to_vec();
    input.extend(encode_candidate(receipt, effects).unwrap());
    ActionInvocation::new(
        ActionSpec {
            name: name.into(),
            risk: ActionRisk::ReadOnly,
        },
        key.into(),
        input.into(),
        TrustTier::UserDirect,
        [],
    )
}

/// A single ordinary integer function with one memory. Fixtures exercise
/// documented resource policy by requesting simple deterministic operations.
pub fn wasm(body: &[u8], pages: u8, table_min: Option<u8>) -> Vec<u8> {
    let mut out = b"\0asm\x01\0\0\0".to_vec();
    let mut section = |id: u8, data: &[u8]| {
        assert!(data.len() < 128);
        out.extend([id, data.len() as u8]);
        out.extend(data);
    };
    section(1, &[1, 0x60, 1, 0x7f, 1, 0x7e]);
    section(3, &[1, 0]);
    if let Some(min) = table_min {
        section(4, &[1, 0x70, 0, min]);
    }
    section(5, &[1, 0, pages]);
    let mut exports = vec![2, 6];
    exports.extend(b"memory");
    exports.extend([2, 0, 11]);
    exports.extend(b"onto_action");
    exports.extend([0, 0]);
    section(7, &exports);
    let mut code = vec![1, (body.len() + 2) as u8, 0];
    code.extend(body);
    code.push(0x0b);
    section(10, &code);
    out
}
