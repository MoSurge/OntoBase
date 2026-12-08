//! M1–M3. Compare the same grounded explanations on a fork and after source removal.
use super::*;
use std::collections::BTreeSet;

struct Access;
#[async_trait]
impl SecurityEvaluator for Access {
    async fn filter_facts(&self, ctx: &AuthContext, facts: &[FactHandle]) -> Result<RoaringBitmap> {
        Ok(facts
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                f.namespace == ctx.namespace && f.policy_tags.is_subset(&ctx.policy_tags)
            })
            .map(|(i, _)| i as u32)
            .collect())
    }
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Ok(Default::default())
    }
}

fn source(id: u64, private: bool, confidence: u16) -> FactChange {
    let mut r = edge(id, private, 0);
    r.fact.object = EncodedValue::int64(1);
    r.fact.confidence = Confidence::from_bits(confidence).unwrap();
    r
}
async fn scheduler(db: &Arc<LocalStorage>, b: &BranchName) -> ReasoningSession {
    let atom = |p| Atom {
        subject: Term::Var(0),
        predicate: PredId::new(p),
        object: Term::Var(1),
    };
    ReasoningSession::open(
        db.clone(),
        db.clone(),
        b.clone(),
        None,
        vec![Rule {
            id: "project-integer".into(),
            head: atom(DERIVED),
            body: vec![atom(SOURCE)],
        }],
        Default::default(),
        Default::default(),
    )
    .await
    .unwrap()
}
async fn members(
    db: &LocalStorage,
    b: &BranchName,
    key: &str,
    changes: Vec<RdfMemberChange>,
) -> CommitEpoch {
    let version = db.branch_version(b).await.unwrap();
    db.commit_rdf(RdfCommit {
        lease: db
            .acquire_write_lease(&version, Duration::from_secs(10))
            .await
            .unwrap(),
        texts: Default::default(),
        fresh_nodes: Default::default(),
        members: changes,
        action: ActionCommit {
            key: ActionReceiptKey {
                branch: b.clone(),
                principal: "operator".into(),
                namespace: "graph".into(),
                action: "mixed-history".into(),
                key: key.into(),
            },
            request_hash: *blake3::hash(key.as_bytes()).as_bytes(),
            expected_head: version.head,
            writes: Default::default(),
            output: Default::default(),
            control: ActionControl::new(Duration::from_secs(10)),
        },
    })
    .await
    .unwrap()
    .commit
}

struct Case {
    epoch: CommitEpoch,
    native: Option<u64>,
    public: bool,
    private_end: i64,
}
async fn verify(db: &Arc<LocalStorage>, branch: &BranchName, cases: &[Case]) -> Vec<String> {
    let reason = scheduler(db, branch).await;
    let head = db.branch_version(branch).await.unwrap().head;
    reason.submit_committed(branch, head).await.unwrap();
    let triple = ReasoningTriple {
        subject: node(1),
        predicate: PredId::new(DERIVED),
        object: EncodedValue::int64(1),
    };
    let mut observed = Vec::new();
    for case in cases {
        for at in [2, 7] {
            for private in [false, true] {
                let ctx = AuthContext {
                    snapshot: SnapshotView {
                        branch: branch.clone(),
                        commit: case.epoch,
                        valid_at: Some(TimestampNs(at)),
                    },
                    principal: "reader".into(),
                    namespace: "graph".into(),
                    policy_tags: if private {
                        ["staff".into()].into()
                    } else {
                        Default::default()
                    },
                };
                let exp = reason
                    .explain_reasoning(&ctx, triple, Default::default(), &Access)
                    .await
                    .unwrap()
                    .unwrap();
                let paths = exp
                    .result
                    .proofs
                    .iter()
                    .map(|p| {
                        assert_eq!(p.leaves.len(), 1);
                        p.leaves[0].sequence()
                    })
                    .collect::<BTreeSet<_>>();
                let mut expected = BTreeSet::from_iter(case.native);
                if case.public {
                    expected.insert(102);
                }
                if private && at < case.private_end {
                    expected.insert(103);
                }
                assert_eq!(paths, expected);
                let score = if paths.contains(&103) {
                    (1, 0)
                } else if case.public {
                    (5, 3)
                } else {
                    (1, 1)
                };
                assert_eq!(
                    exp.result.scores.viterbi,
                    ExactDyadic {
                        numerator_le: vec![score.0],
                        fractional_bits: score.1
                    }
                );
                assert_eq!(
                    exp.result.score_counts.iter().map(|(_, n)| n).sum::<u64>(),
                    expected.len() as u64
                );
                let ids = exp
                    .result
                    .proofs
                    .iter()
                    .map(|p| p.leaves[0])
                    .collect::<Vec<_>>();
                let terms = db.rdf_members(&ctx.snapshot, &ids).await.unwrap();
                for (id, term) in ids.iter().zip(terms) {
                    let expected = match id.sequence() {
                        102 => Some(PUBLIC),
                        103 => Some(PRIVATE),
                        _ => None,
                    };
                    assert_eq!(term.as_ref().map(|r| r.terms.as_ref()), expected);
                }
                observed.push(format!("{:?}", exp.result));
            }
        }
    }
    observed
}
const PUBLIC: &[u8] = br#""01"^^<http://www.w3.org/2001/XMLSchema#integer>"#;
const PRIVATE: &[u8] = br#""1"^^<http://www.w3.org/2001/XMLSchema#integer>"#;

#[tokio::test(flavor = "current_thread")]
async fn mixed_proof_scores_and_terms_survive_fork_then_offline_restoration() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let db = Arc::new(LocalStorage::open(src.path(), []).unwrap());
    let branch = db.ensure_main(TENANT).unwrap();
    let mut model = OntologyDefinition::new(1, 1);
    for p in [SOURCE, DERIVED] {
        model.tbox.predicates.insert(
            p,
            Property {
                name: format!("urn:p{p}"),
                datatype: Datatype::Int64,
                domain: None,
                range: None,
            },
        );
    }
    db.register_ontology(TENANT, &model).unwrap();
    let mut next = db.read_manifest(&branch, None).await.unwrap();
    let expected_head = next.commit;
    next.schema = SchemaEpoch(1);
    next.commit.0 += 1;
    db.commit_manifest(ManifestDelta {
        next,
        expected_head,
    })
    .await
    .unwrap();
    let mut a = source(101, false, 0x3800);
    let e1 = write(&db, &branch, vec![source(100, false, 0x3800)]).await;
    let e2 = write(&db, &branch, vec![a.clone()]).await;
    let public = RdfMemberChange {
        change: source(102, false, 0x3900),
        terms: Bytes::from_static(PUBLIC),
    };
    let mut hidden = RdfMemberChange {
        change: source(103, true, 0x3c00),
        terms: Bytes::from_static(PRIVATE),
    };
    let e3 = members(&db, &branch, "coexist", vec![public, hidden.clone()]).await;
    a.fact.handle.id = FactId::new(TENANT.0, 104).unwrap();
    let e4 = write(&db, &branch, vec![a.clone()]).await;
    a.kind = ChangeKind::Retract;
    let e5 = write(&db, &branch, vec![a]).await;
    hidden.change.fact.valid = ValidInterval::new(TimestampNs(0), Some(TimestampNs(5))).unwrap();
    let e6 = members(&db, &branch, "shorten", vec![hidden.clone()]).await;
    hidden.change.kind = ChangeKind::Retract;
    let e7 = members(&db, &branch, "withdraw", vec![hidden]).await;
    let cases = [
        (e1, Some(100), false, 0),
        (e2, Some(101), false, 0),
        (e3, Some(101), true, 20),
        (e4, Some(104), true, 20),
        (e5, None, true, 20),
        (e6, None, true, 5),
        (e7, None, true, 0),
    ]
    .map(|(epoch, native, public, private_end)| Case {
        epoch,
        native,
        public,
        private_end,
    });
    let reference = verify(&db, &branch, &cases).await;
    let fork = BranchName {
        tenant: TENANT,
        name: "mixed-history".into(),
    };
    db.create_branch(&branch, &fork).await.unwrap();
    assert_eq!(reference, verify(&db, &fork, &cases).await);
    let limits = BundleLimits {
        max_objects: 128,
        max_bytes: 32 << 20,
        max_chunk_bytes: 65536,
    };
    let manifest = db
        .export_bundle(&db.branch_version(&branch).await.unwrap(), limits)
        .await
        .unwrap();
    let dest = LocalStorage::open(dst.path(), []).unwrap();
    let target = dest
        .branch_version(&dest.ensure_main(TENANT).unwrap())
        .await
        .unwrap();
    for object in &manifest.objects {
        for offset in (0..object.length).step_by(65536) {
            let size = (object.length - offset).min(65536) as u32;
            let bytes = db
                .read_bundle_chunk(&manifest.source, object, offset, size)
                .await
                .unwrap();
            dest.stage_bundle_chunk(
                &target,
                &manifest,
                BundleChunk {
                    digest: object.digest,
                    offset,
                    bytes,
                },
                limits,
            )
            .await
            .unwrap();
        }
    }
    drop(db);
    src.close().unwrap();
    dest.import_bundle(&target, &manifest, limits)
        .await
        .unwrap();
    drop(dest);
    let reopened = Arc::new(LocalStorage::open(dst.path(), []).unwrap());
    assert_eq!(reference, verify(&reopened, &branch, &cases).await);
    eprintln!(
        "epochs=7 time_cuts=2 auth_contexts=2 stores=3 checked_projections=84 fork_and_restored_transcript_differences=0"
    );
}
