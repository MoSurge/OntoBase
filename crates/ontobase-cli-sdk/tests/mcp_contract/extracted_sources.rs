use super::*;
use ontobase_cli_sdk::{Embedded, language::Dialect};

#[path = "custom_analyzer.rs"]
mod custom_analyzer;

fn cls(n: u64) -> NodeId {
    NodeId::Concept(ConceptId::new(TENANT.0, n).unwrap())
}
fn field(f: &FactRecord, text: Option<&str>) -> FieldChange {
    FieldChange {
        fact: f.clone(),
        model_id: 1,
        format: FieldFormat::Text,
        value: text.map(|t| FieldValue::Text(t.into())),
    }
}
async fn verify_views(
    db: &Embedded,
    e: CommitEpoch,
    paper: NodeId,
    peer: &FactRecord,
    visible: bool,
) {
    let ctx = db
        .context("operator", "records", Some(e), Some(TimestampNs(0)))
        .await
        .unwrap();
    let host = db.host();
    for (dialect, statement) in [
        (Dialect::Gql, "MATCH (a:Paper)-[:peer]->(b) RETURN b"),
        (
            Dialect::Pgq,
            "SELECT b FROM GRAPH_TABLE(g MATCH (a:Paper)-[:peer]->(b) COLUMNS (b))",
        ),
    ] {
        let result = db
            .query(ctx.clone(), dialect, statement, &Default::default())
            .await
            .unwrap();
        assert_eq!(
            !result.rows.is_empty(),
            visible,
            "{statement} at {e:?}: {result:?}"
        );
        assert!(
            result
                .rows
                .iter()
                .all(|row| row.values == [json!(node_hex(node(7)))]),
            "{statement} returned an unexpected peer: {result:?}"
        );
    }
    assert_eq!(
        host.alias_facts(&ctx, paper)
            .await
            .unwrap()
            .iter()
            .any(|r| r.fact.handle.id == peer.handle.id),
        visible
    );
    let goal = ReasoningTriple {
        subject: paper,
        predicate: PredId::new(11),
        object: peer.object,
    };
    if visible
        && db
            .context("operator", "records", None, Some(TimestampNs(0)))
            .await
            .unwrap()
            .snapshot
            .commit
            == e
    {
        let graph = ontobase_segment::graph::GraphBudget {
            max_segments: 8,
            max_nodes: 256,
            max_edges: 4096,
        };
        let decision = host
            .action_context(
                ctx.clone(),
                TrustTier::ExternalUntrusted,
                graph,
                Default::default(),
            )
            .await
            .unwrap();
        let hypothetical = SandboxRequest {
            goal: L1Query {
                subject: Some(paper),
                predicate: peer.predicate,
                object: Some(peer.object),
            },
            delta: OverlayDelta {
                changes: vec![FactChange {
                    kind: ChangeKind::Retract,
                    fact: peer.clone(),
                }],
            },
            budget: Default::default(),
        };
        let impact = host
            .what_if(&ctx, hypothetical.clone())
            .await
            .expect("authorized sandbox can retract the pinned source interval");
        let preview = decision
            .preview_approval(
                "review".into(),
                "preview-only".into(),
                paper.to_be_bytes().to_vec().into(),
                ActionControl::new(Duration::from_secs(10)),
                |_, _| Ok(hypothetical),
            )
            .await
            .unwrap();
        assert!(matches!(
            preview,
            ActionOutcome::ApprovalPending(ApprovalTicket {
                impact: ApprovalImpact::Simulated { withdrawals, .. },
                ..
            }) if withdrawals==impact.removed.len() as u64 && withdrawals>0
        ));
    }
    assert_eq!(
        host.explain_reasoning(&ctx, goal, Default::default())
            .await
            .unwrap()
            .is_some(),
        visible
    );
    let service = DecisionService::new(host.clone());
    let cancel = CallCancel::default();
    let caller = external();
    let id = service
        .start(&caller, "main", Some(e), TimestampNs(0), &cancel)
        .await
        .unwrap();
    let hits = service
        .call(
            &caller,
            "onto_ground_entities",
            json!({"context_id":id,"query":{"text":"marker"},"top_k":8}),
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(
        hits["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["entity"] == node_hex(paper)),
        visible
    );
    let person = node_hex(node(7));
    let expand=service.call(&caller,"onto_expand_context",json!({"context_id":id,"seeds":[{"id":person,"weight":1}],"root":person,"budget_tokens":8192,"include_proofs":true}),&cancel).await.unwrap();
    assert_eq!(
        expand["context_ndjson"]
            .as_str()
            .unwrap()
            .contains(&node_hex(paper)),
        visible
    );
    let triple = json!({"subject":node_hex(paper),"predicate":"00000006","object":{"node":person}});
    let overlay=service.call(&caller,"onto_simulate_hypothesis",json!({"context_id":id,"goal":triple,"delta":[{"op":"retract","triple":triple,"fact_id":node_hex(NodeId::Fact(peer.handle.id)),"valid_start_ns":peer.valid.start().0.to_string()}]}),&cancel).await;
    if visible {
        assert!(!overlay.unwrap()["removed"].as_array().unwrap().is_empty());
    } else {
        assert!(matches!(overlay, Err(Error::PermissionDenied)));
    }
    let mut input = paper.to_be_bytes().to_vec();
    input.extend_from_slice(&[0; 32]);
    let req = ActionInvocation::new(
        ActionSpec {
            name: "review".into(),
            risk: ActionRisk::AutoCommit,
        },
        "rights-test".into(),
        input.into(),
        TrustTier::UserDirect,
        [],
    );
    let result = host.invoke(req, &ctx).await;
    if visible {
        assert_eq!(result.unwrap(), ActionOutcome::ApprovalRequired);
    } else {
        assert!(result.is_err());
    }
}

#[test]
fn passage_replacement_preserves_independent_sources_and_closed_snapshots_across_protocols() {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(two_sources());
}
async fn two_sources() {
    let dir = tempfile::tempdir().unwrap();
    let db = Embedded::open(dir.path(), TENANT, "main").await.unwrap();
    let mut m =
        OntologyDefinition::from_bytes(include_bytes!("../fixtures/chk08-ontology.json")).unwrap();
    m.actions = model().actions;
    m.tbox.predicates.insert(
        11,
        Property {
            name: "knownPeer".into(),
            datatype: Datatype::Node,
            domain: None,
            range: None,
        },
    );
    m.rbox.chains.insert(11, vec![vec![6]]);
    db.install_module(RECEIPT_WASM).unwrap();
    db.define_schema(&m, SchemaEpoch(0)).await.unwrap();
    let mut changes = vec![fact(
        71,
        7,
        1,
        EncodedValue::node(cls(3)),
        TrustTier::UserDirect,
    )];
    let mut bodies = Vec::new();
    for i in [31, 32] {
        changes.push(fact(
            i,
            i,
            1,
            EncodedValue::node(cls(2)),
            TrustTier::UserDirect,
        ));
        let body = fact(
            i + 100,
            i,
            4,
            EncodedValue::inline_text("source").unwrap(),
            TrustTier::ExternalUntrusted,
        );
        bodies.push(body.fact.clone());
        changes.push(body);
    }
    let mut e = db
        .write(
            WriteBatch {
                changes,
                ..Default::default()
            },
            MediaBatch {
                nodes: vec![(node(7), true), (node(31), true), (node(32), true)],
                fields: bodies.iter().map(|f| field(f, Some("source"))).collect(),
            },
            None,
        )
        .await
        .unwrap();
    let service = Arc::new(DecisionService::new(db.host()));
    let mut paper = None;
    for (i, body) in bodies.iter().enumerate() {
        let id = service
            .start(
                &external(),
                "main",
                Some(e),
                TimestampNs(0),
                &CallCancel::default(),
            )
            .await
            .unwrap();
        let mut client = Client::with_service(service.clone(), i == 1).await;
        let document =
            json!({"identity":["PKEY"],"peer":[node_hex(node(7))],"title":["marker"]}).to_string();
        let resp=client.call(request(91,"ontobase/extract",json!({"context_id":id,"input":{"class":node_hex(class()),"passage":node_hex(body.subject),"body_fact":node_hex(NodeId::Fact(body.handle.id)),"document":document,"query":"","idempotency_key":format!("source-{i}")}}))).await;
        let data = &resp["result"]["structuredContent"];
        assert_eq!(
            data["disposition"],
            if i == 0 { "created" } else { "merged" },
            "{resp}"
        );
        let subject = ontobase_cli_sdk::wire::node(data["subject"].as_str().unwrap()).unwrap();
        assert_eq!(paper.get_or_insert(subject), &subject);
        e = CommitEpoch(data["commit"].as_str().unwrap().parse().unwrap());
    }
    let paper = paper.unwrap();
    let ctx = db
        .context("operator", "records", Some(e), Some(TimestampNs(0)))
        .await
        .unwrap();
    let facts = db.host().alias_facts(&ctx, paper).await.unwrap();
    let peer = facts
        .iter()
        .find(|r| r.fact.predicate == PredId::new(6))
        .unwrap()
        .fact
        .clone();
    // A point projection clips the valid span. Retraction identifies the original
    // stored interval by its valid_start and FactId, including the open-left boundary.
    let key = SpoKey {
        kind: FactKind::Stated,
        subject: paper,
        predicate: peer.predicate,
        object: peer.object,
    };
    let mut history = ctx.snapshot.clone();
    history.valid_at = None;
    let peer = futures_util::TryStreamExt::try_collect::<Vec<_>>(
        db.host()
            .storage()
            .scan_spo(
                SpoRange {
                    start: std::ops::Bound::Included(key.clone()),
                    end: std::ops::Bound::Included(key),
                },
                history,
            )
            .await
            .unwrap(),
    )
    .await
    .unwrap()
    .into_iter()
    .find(|r| r.fact.handle.id == peer.handle.id)
    .unwrap()
    .fact;
    let title = &facts
        .iter()
        .find(|r| r.fact.predicate == PredId::new(5))
        .unwrap()
        .fact;
    e = db
        .write(
            WriteBatch::default(),
            MediaBatch {
                nodes: vec![(paper, true)],
                fields: vec![field(title, Some("marker"))],
            },
            Some(e),
        )
        .await
        .unwrap();
    let initial = e;
    for (i, b) in bodies.iter().enumerate() {
        e = db
            .write(
                WriteBatch {
                    changes: vec![FactChange {
                        kind: ChangeKind::Retract,
                        fact: b.clone(),
                    }],
                    ..Default::default()
                },
                MediaBatch {
                    nodes: vec![],
                    fields: vec![field(b, None)],
                },
                Some(e),
            )
            .await
            .unwrap();
        verify_views(&db, e, paper, &peer, i == 0).await;
    }
    verify_views(&db, initial, paper, &peer, true).await;
    println!(
        "stdio create + HTTP merge; independent source retained, both roots withdrawn, historical snapshot restored; PGQ/GQL, aliases, EXPLAIN, ground, expand, What-If and KBox checked"
    );
}
