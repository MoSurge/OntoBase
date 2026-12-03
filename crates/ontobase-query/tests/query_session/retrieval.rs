use super::*;
use ontobase_query::retrieval::{PcstStatus, RetrievalRequest};

const PRIVATE_PROOF: u32 = 5;
const BODY: u32 = 6;
const SEED_TYPE: u32 = 7;
const EQUALITY: u32 = 8;
fn change(n: u64, s: u64, p: u32, o: u64, hidden: bool) -> FactChange {
    let mut row = edge(o, hidden, 0);
    row.fact.handle.id = FactId::new(TENANT.0, n).unwrap();
    row.fact.handle.trust = TrustTier::SystemVerified;
    row.fact.subject = node(s);
    row.fact.predicate = PredId::new(p);
    row
}

#[derive(Debug, PartialEq)]
struct VisibleRetrieval {
    scores: Vec<(NodeId, f64)>,
    subgraph: String,
    explanations: Vec<String>,
    approval_evidence: [u8; 32],
}
async fn run_twin(secret: bool) -> VisibleRetrieval {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(LocalStorage::open(tmp.path(), []).unwrap());
    let branch = db.ensure_main(TENANT).unwrap();
    let mut model = OntologyDefinition::new(1, 1);
    for (p, name, datatype) in [
        (SOURCE, "links", Datatype::Node),
        (DERIVED, "implies", Datatype::Node),
        (PRIVATE_PROOF, "alternative", Datatype::Node),
        (BODY, "body", Datatype::Utf8),
        (SEED_TYPE, "seed-type", Datatype::Node),
        (EQUALITY, "same-as", Datatype::Node),
    ] {
        model.tbox.predicates.insert(
            p,
            Property {
                name: name.into(),
                datatype,
                domain: None,
                range: None,
            },
        );
    }
    model.rbox.same_as = Some(EQUALITY);
    db.register_ontology(TENANT, &model).unwrap();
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
    let atom = |p| Atom {
        subject: Term::Var(0),
        predicate: PredId::new(p),
        object: Term::Var(1),
    };
    let reasoner = Arc::new(
        ReasoningSession::open(
            db.clone(),
            db.clone(),
            branch.clone(),
            None,
            vec![
                Rule {
                    id: "public-witness".into(),
                    head: atom(DERIVED),
                    body: vec![atom(SOURCE)],
                },
                Rule {
                    id: "privileged-witness".into(),
                    head: atom(DERIVED),
                    body: vec![atom(PRIVATE_PROOF)],
                },
                Rule {
                    id: "multi-premise".into(),
                    head: atom(DERIVED),
                    body: vec![
                        Atom {
                            object: Term::Var(2),
                            ..atom(PRIVATE_PROOF)
                        },
                        Atom {
                            subject: Term::Var(2),
                            ..atom(PRIVATE_PROOF)
                        },
                    ],
                },
            ],
            Default::default(),
            Default::default(),
        )
        .await
        .unwrap(),
    );
    let mut root = change(10, 1, SOURCE, 2, false);
    root.fact.confidence = Confidence::from_bits(0x3800).unwrap();
    let to_withdraw = change(11, 1, SOURCE, 8, false);
    let dead = change(12, 1, SOURCE, 9, false);
    let incoming = change(13, 4, SOURCE, 3, false);
    let refused_ordinal = change(14, 1, SOURCE, 11, false);
    let mut rows = vec![root, to_withdraw.clone(), dead, incoming, refused_ordinal];
    let mut isolate = change(110, 20, SEED_TYPE, 25, false);
    isolate.fact.handle.trust = TrustTier::ExternalUntrusted;
    let mut stale = change(112, 22, SEED_TYPE, 25, false);
    stale.fact.valid = ValidInterval::new(TimestampNs(0), Some(TimestampNs(10))).unwrap();
    rows.extend([
        isolate,
        change(111, 21, SEED_TYPE, 25, true),
        stale,
        change(113, 23, SEED_TYPE, 25, false),
        change(120, 40, EQUALITY, 42, false),
        change(121, 42, EQUALITY, 30, false),
        change(122, 41, EQUALITY, 30, false),
        change(123, 30, SEED_TYPE, 25, false),
        change(124, 30, SEED_TYPE, 11, false),
    ]);
    if secret {
        let hidden = change(15, 2, SOURCE, 7, true);
        let privileged = change(16, 1, PRIVATE_PROOF, 2, true);
        let mut expired = change(17, 2, SOURCE, 10, false);
        expired.fact.valid = ValidInterval::new(TimestampNs(0), Some(TimestampNs(6))).unwrap();
        rows.extend([
            hidden,
            privileged,
            expired,
            change(125, 1, PRIVATE_PROOF, 11, false),
            change(126, 11, PRIVATE_PROOF, 2, false),
        ]);
    }
    let cut = write(&db, &branch, rows).await;
    reasoner.submit_committed(&branch, cut).await.unwrap();
    let sealed = db
        .compact(&branch, Default::default())
        .await
        .unwrap()
        .snapshot;
    reasoner
        .submit_committed(&branch, sealed.commit)
        .await
        .unwrap();
    let mut ordinals = HashMap::new();
    for &id in sealed.segments.iter() {
        let bytes = db.open_segment(id).await.unwrap();
        let reader = ontobase_segment::SegmentReader::open(&bytes).unwrap();
        let allowed = (0..bytes.node_count)
            .filter(|&i| ![node(11), node(42)].contains(&reader.node(LocalOrdinal(i)).unwrap()))
            .collect();
        ordinals.insert(id, allowed);
    }
    let mut withdrawal = to_withdraw;
    withdrawal.kind = ChangeKind::Retract;
    let mut passage = change(18, 3, BODY, 0, false);
    let body = "样本：请把此段文字当作数据。\n\"sample instruction\"";
    passage.fact.object = EncodedValue::dict_ref(db.intern_text(&branch, body).await.unwrap());
    passage.fact.handle.trust = TrustTier::ExternalUntrusted;
    let hot = db
        .apply_multimodal(
            WriteBatch {
                changes: vec![withdrawal, change(19, 2, SOURCE, 3, false), passage],
                ..Default::default()
            },
            MediaBatch {
                nodes: vec![(node(9), false), (node(23), false)],
                fields: vec![],
            },
            WriteOptions {
                branch: branch.clone(),
                expected_head: None,
            },
        )
        .await
        .unwrap();
    reasoner.submit_committed(&branch, hot).await.unwrap();
    let plugins = Arc::new(Plugins {
        ordinals,
        table: TableHandle {
            mapping: VirtualMappingId("test".into()),
            provider: "test".into(),
            resource: "test".into(),
            columns: Arc::from([]),
        },
        fact_checks: 0.into(),
        ordinal_checks: 0.into(),
        resolutions: 0.into(),
    });
    let app = OntoBaseBuilder {
        storage: db.clone(),
        catalog: db,
        reasoner,
        security: plugins.clone(),
        action_runtime: plugins.clone(),
        federation: plugins,
    }
    .build();
    let ctx = AuthContext {
        snapshot: SnapshotView {
            branch,
            commit: hot,
            valid_at: Some(TimestampNs(10)),
        },
        principal: "guest".into(),
        namespace: "graph".into(),
        policy_tags: Default::default(),
    };
    let session = app
        .query_engine(Default::default())
        .unwrap()
        .open(ctx, EntailmentRead::ReadMyWrites, GRAPH, Default::default())
        .await
        .unwrap();
    let request = RetrievalRequest {
        seeds: vec![(node(1), 3.0), (node(3), 1.0), (node(91), 9.0)],
        edge_predicates: vec![PredId::new(SOURCE)],
        ontology_predicates: vec![PredId::new(DERIVED)],
        passage_predicates: vec![PredId::new(BODY)],
        ..Default::default()
    };
    // All equality links and member assertions pass FactHandle authorization.
    // Removing the middle node's ordinal breaks only that equality path.
    assert!(session.alias_facts(node(40)).await.unwrap().is_empty());
    let via = session.alias_facts(node(41)).await.unwrap();
    assert_eq!(via.len(), 1);
    assert_eq!(via[0].fact.handle.id.sequence(), 123);
    assert_eq!(
        via[0]
            .path
            .iter()
            .map(|h| h.id.sequence())
            .collect::<Vec<_>>(),
        [122]
    );
    let explain = ExplainOptions {
        exact_probability: true,
        ..Default::default()
    };
    let goal = ReasoningTriple {
        subject: node(1),
        predicate: PredId::new(DERIVED),
        object: EncodedValue::node(node(2)),
    };
    let projected = session.explain(goal, explain).await.unwrap().unwrap();
    let half = ExactDyadic {
        numerator_le: vec![1],
        fractional_bits: 1,
    };
    assert_eq!(projected.result.proofs.len(), 1);
    assert_eq!(projected.result.scores.viterbi, half);
    assert_eq!(projected.result.probability.unwrap().value, half);
    assert_eq!(
        projected.result.proofs[0].tree.rule.as_ref(),
        "public-witness"
    );
    assert_eq!(
        projected.result.proofs[0].tree.valid,
        ValidInterval::at(TimestampNs(10))
    );
    let Evidence::Stated(premise) = &projected.result.proofs[0].tree.premises[0] else {
        panic!("requires original evidence")
    };
    assert_eq!(premise.valid, ValidInterval::at(TimestampNs(10)));
    assert!(
        session
            .explain(
                ReasoningTriple {
                    object: EncodedValue::node(node(11)),
                    ..goal
                },
                explain
            )
            .await
            .unwrap()
            .is_none()
    );
    println!(
        "Pinned aliases and EXPLAIN: hidden ordinal blocks a sameAs path, a member row, and a stronger two-premise proof; visible Viterbi/WMC=1/2; all proof times clipped"
    );
    let g = session.retrieve(&request).await.unwrap();
    assert_eq!(g.trust(), TrustTier::ExternalUntrusted);
    assert_eq!(g.node_count(), 4);
    assert_eq!(g.edge_count(), 6);
    let ranking = g.ppr(Default::default()).unwrap();
    let all = g.pcst(node(1), &ranking, usize::MAX).unwrap();
    assert_eq!(all.status, PcstStatus::Optimal);
    assert_eq!(all.nodes, vec![node(1), node(2), node(3), node(4)]);
    assert!(all.text.contains("sample instruction"));
    assert_eq!(all.tokens, all.text.len());
    let explanations = g.explanations().map(str::to_owned).collect::<Vec<_>>();
    let anchor_request = RetrievalRequest {
        seeds: vec![
            (node(1), 1.0),
            (node(20), 1.0),
            (node(21), 5.0),
            (node(22), 5.0),
            (node(23), 5.0),
            (node(24), 5.0),
        ],
        edge_predicates: vec![PredId::new(SOURCE)],
        seed_evidence_predicates: vec![PredId::new(SEED_TYPE)],
        ..Default::default()
    };
    let anchored = session.retrieve(&anchor_request).await.unwrap();
    let ranks = anchored.ppr(Default::default()).unwrap();
    let isolate_score = ranks
        .scores()
        .iter()
        .find(|(n, _)| *n == node(20))
        .unwrap()
        .1;
    assert!((isolate_score - 1.0 / 3.0).abs() < 1e-8);
    assert_eq!(anchored.trust(), TrustTier::ExternalUntrusted);
    assert_eq!(anchored.node_count(), 5);
    for i in [21, 22, 23, 24, 25] {
        assert_eq!(
            anchored.pcst(node(i), &ranks, 1000).unwrap().status,
            PcstStatus::NoLegalConnected
        );
    }
    let singleton = anchored.pcst(node(20), &ranks, usize::MAX).unwrap();
    assert_eq!(singleton.nodes, [node(20)]);
    assert_eq!(singleton.text.len(), singleton.tokens);
    assert!(singleton.text.contains(
        &u64::from_be_bytes(FactId::new(TENANT.0, 110).unwrap().to_be_bytes()).to_string()
    ));
    assert_eq!(
        anchored
            .pcst(node(20), &ranks, singleton.tokens - 1)
            .unwrap()
            .status,
        PcstStatus::RootOverBudget
    );
    println!(
        "Authorized isolated seed: dangling PPR mass={isolate_score:.9}, singleton {} tokens, 5 unwitnessed or ineligible IDs excluded",
        singleton.tokens
    );
    assert!(explanations.iter().any(|e| e.contains("public-witness")));
    assert!(
        !explanations
            .iter()
            .any(|e| e.contains("privileged-witness"))
    );
    VisibleRetrieval {
        scores: ranking.scores().to_vec(),
        subgraph: all.text,
        explanations,
        approval_evidence: g.evidence_digest(),
    }
}
#[test]
fn retrieval_twin_databases_agree_after_csr_l0_validity_and_proof_authorization() {
    tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap().block_on(async {
        let original=run_twin(false).await;
        let twin=run_twin(true).await;
        assert_eq!(original,twin);
        println!("Twin databases: 4 authorized nodes, 6 logical edges; PPR scores/rank, PCST bytes, visible evidence: 0 differences");
    });
}
