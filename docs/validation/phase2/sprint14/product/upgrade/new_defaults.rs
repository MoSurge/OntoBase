//! Additional consumer tests for the new optional interfaces. The old mocks are unchanged.
use super::*;

#[tokio::test(flavor = "current_thread")]
async fn old_six_plugins_reject_explicit_governance_before_any_catalog_or_fact_scan() {
    let ctx = context();
    let engine = ontobase_query::QueryEngine::new(
        Arc::new(Storage),
        Arc::new(Catalog),
        Arc::new(Reasoner),
        Arc::new(Security::default()),
        Arc::new(Federation),
        Default::default(),
    )
    .unwrap();
    let view = GovernanceView::AuthorizedDomain;
    let graph = ontobase_segment::graph::GraphBudget {
        max_edges: 8,
        max_nodes: 8,
        max_segments: 8,
    };
    assert!(matches!(
        engine
            .open_with_view(
                ctx.clone(),
                EntailmentRead::ReadMyWrites,
                graph,
                Default::default(),
                view
            )
            .await,
        Err(Error::Unsupported {
            operation: "RDF authorization scope"
        })
    ));
    assert!(matches!(
        engine
            .open_rdf_with_view(ctx, Default::default(), view)
            .await,
        Err(Error::Unsupported {
            operation: "RDF authorization scope"
        })
    ));
    eprintln!(
        "explicit_authorized_domain_native=Unsupported explicit_authorized_domain_rdf=Unsupported catalog_dispatches=0"
    );
}

#[test]
fn old_plugins_reject_history_and_rdf_without_invoking_writer_or_action() {
    block_on(async {
        let actions = Arc::new(Actions::default());
        let sec = Arc::new(Security::default());
        let engine = runtime(sec.clone(), actions.clone());
        let ctx = context();
        assert!(matches!(
            sec.historical_grants(&ctx, &[]).await,
            Err(Error::Unsupported { .. })
        ));
        assert!(matches!(
            sec.authorize_rdf_scope(&ctx).await,
            Err(Error::Unsupported { .. })
        ));
        let store = engine.storage();
        let b = ctx.snapshot.branch.clone();
        assert!(matches!(
            store.rdf_scope_candidates(&ctx).await,
            Err(Error::Unsupported { .. })
        ));
        assert!(matches!(
            store.rdf_graph_edges(&ctx.snapshot, 100).await,
            Err(Error::Unsupported { .. })
        ));
        assert!(matches!(
            store.rdf_members(&ctx.snapshot, &[]).await,
            Err(Error::Unsupported { .. })
        ));
        assert!(matches!(
            store
                .rdf_node_liveness(&ctx.snapshot, CommitEpoch(0), &[])
                .await,
            Err(Error::Unsupported { .. })
        ));
        assert!(matches!(
            store
                .next_rdf_stated_commit(&b, None, ctx.snapshot.commit)
                .await,
            Err(Error::Unsupported { .. })
        ));
        let key = ActionReceiptKey {
            branch: b.clone(),
            principal: "reader".into(),
            namespace: "sales".into(),
            action: "import-rdf".into(),
            key: "u7".into(),
        };
        assert!(matches!(
            store.lookup_rdf_receipt(&key, [0; 32]).await,
            Err(Error::Unsupported { .. })
        ));
        // A call into the old apply_batch with this non-main branch panics.
        // Success therefore requires rejecting the request before that call.
        let control = ActionControl::new(Duration::from_secs(2));
        let foreign = BranchName {
            tenant: b.tenant,
            name: "u7-forbidden-write".into(),
        };
        let req = RdfCommit {
            action: ActionCommit {
                key: ActionReceiptKey {
                    branch: foreign.clone(),
                    ..key
                },
                request_hash: [0; 32],
                expected_head: ctx.snapshot.commit,
                writes: Default::default(),
                output: Default::default(),
                control,
            },
            lease: WriteLease::issued(foreign, 0, 0),
            texts: Default::default(),
            fresh_nodes: Default::default(),
            members: Vec::new(),
        };
        assert!(matches!(
            store.commit_rdf(req).await,
            Err(Error::Unsupported { .. })
        ));
        assert_eq!(actions.0.load(Ordering::Relaxed), 0);
        eprintln!(
            "optional_reads=5 receipt_lookups=1 history_grant_denials=1 scope_denials=1 rdf_writes_rejected=1 legacy_write_dispatches=0 actions=0"
        );
    })
}
