//! Q5 compares the complete public wire bytes from two independent stores.
#[path = "view_rounds/cache_isolation.rs"]
mod cache_isolation;
#[path = "view_rounds/host.rs"]
mod host;
mod view_rounds;
use ontobase_cli_sdk::{
    Embedded,
    interop::{export_rdf_bounded_with_view, import_rdf, sparql_bounded_with_view},
    mcp::CallCancel,
    rdf::{self, Format, Span, Term, Triple, profile},
};
use ontobase_id::{EntityId, Value};
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_traits::*;
use std::{path::Path, time::Duration};

const TENANT: TenantId = TenantId(7);
const CAP: usize = 2048;
const QUERIES: [&str; 9] = [
    "SELECT ?s ?v WHERE { ?s ?p ?v }",
    "SELECT DISTINCT ?s WHERE { ?s <urn:p> ?v }",
    "SELECT ?v WHERE { ?s ?p ?v } ORDER BY ?s ?v LIMIT 2 OFFSET 1",
    "ASK { <urn:a> <urn:one> <urn:b> }",
    "CONSTRUCT { ?s <urn:p> ?o . ?s <urn:secret> ?o } WHERE { ?s <urn:p> ?o }",
    "SELECT ?s WHERE { { ?s <urn:p> ?v } UNION { ?s <urn:one> ?v } }",
    "SELECT ?s ?v WHERE { ?s <urn:p> ?o OPTIONAL { ?s <urn:expired> ?v } }",
    "SELECT ?x WHERE { <urn:b> ^<urn:p>/<urn:p> ?x }",
    "SELECT ?x WHERE { <urn:a> <urn:p>{0,3} ?x }",
];
fn schema() -> OntologyDefinition {
    let mut model = OntologyDefinition::new(1, 1);
    for (id, name, ty) in [
        (2, "urn:p", Datatype::Node),
        (3, "urn:one", Datatype::Node),
        (4, "urn:equality", Datatype::Node),
        (5, "urn:secret", Datatype::Int64),
        (6, "urn:expired", Datatype::Node),
        (7, "urn:derived", Datatype::Node),
        (8, "urn:hidden:edge", Datatype::Node),
    ] {
        model.tbox.predicates.insert(
            id,
            Property {
                name: name.into(),
                datatype: ty,
                domain: None,
                range: None,
            },
        );
    }
    model.rbox.same_as = Some(4);
    model.rbox.functional.insert(3);
    model.rbox.chains.insert(7, vec![vec![2, 2]]);
    model
}
fn native(
    id: u64,
    s: NodeId,
    p: u32,
    o: EncodedValue,
    secret: bool,
    start: i64,
    end: Option<i64>,
) -> FactChange {
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(TENANT.0, id).unwrap(),
                tenant: TENANT,
                kind: FactKind::Stated,
                namespace: "public".into(),
                policy_tags: if secret {
                    std::collections::BTreeSet::from(["secret".into()]).into()
                } else {
                    Default::default()
                },
                trust: TrustTier::UserDirect,
            },
            subject: s,
            predicate: PredId::new(p),
            object: o,
            valid: ValidInterval::new(TimestampNs(start), end.map(TimestampNs)).unwrap(),
            confidence: if secret {
                Confidence::ONE
            } else {
                Confidence::from_bits(0x3800).unwrap()
            },
            props_ref: None,
        },
    }
}
async fn write(db: &Embedded, changes: Vec<FactChange>) -> CommitEpoch {
    db.write(
        WriteBatch {
            changes,
            properties: vec![],
        },
        Default::default(),
        None,
    )
    .await
    .unwrap()
}
async fn blank_node_control(db: &Embedded, extra: bool) {
    let mut ctx = db.context("operator", "public", None, None).await.unwrap();
    ctx.policy_tags.insert("secret".into());
    let assertion = profile::Assertion {
        triple: Triple {
            subject: Term::Blank("staff_only".into()),
            predicate: "urn:hidden:edge".into(),
            object: Term::Iri("urn:hidden:target".into()),
        },
        metadata: Some(profile::Metadata {
            id: Term::Iri("urn:hidden:assertion".into()),
            valid_start: 0,
            valid_end: None,
            confidence_bits: Confidence::ONE.to_bits(),
            kind: FactKind::Stated,
            reported_trust: TrustTier::ExternalUntrusted,
            namespace: "public".into(),
            source_commit: 1,
            source: None,
            policy_refs: vec!["urn:ontobase:policy:tag:736563726574".into()],
            premises: vec![],
        }),
        span: Span {
            start: 0,
            end: 0,
            line: 1,
            column: 1,
        },
    };
    // Both imports make a source commit. A receipt for an empty document would
    // leave the control branch at its previous epoch.
    let mut tick = assertion.clone();
    tick.triple.subject = Term::Iri("urn:clock:source".into());
    tick.triple.predicate = "urn:expired".into();
    tick.triple.object = Term::Iri("urn:clock:target".into());
    tick.metadata.as_mut().unwrap().id = Term::Iri("urn:clock:tick".into());
    let mut rows = vec![tick];
    if extra {
        rows.push(assertion);
    }
    let bytes = rdf::serialize(Format::NTriples, &profile::encode(&rows).unwrap()).unwrap();
    import_rdf(
        db,
        &ctx,
        Format::NTriples,
        &bytes,
        None,
        "blank-control",
        &CallCancel::default(),
    )
    .await
    .unwrap();
}
async fn seed(path: &Path, extra: bool) -> [CommitEpoch; 3] {
    let db = Embedded::open(path, TENANT, "main").await.unwrap();
    db.define_schema(&schema(), SchemaEpoch(0)).await.unwrap();
    let before = db.context("operator", "public", None, None).await.unwrap();
    let text=b"<urn:a> <urn:p> <urn:b> .\n<urn:b> <urn:p> <urn:a> .\n<urn:a> <urn:one> <urn:b> .\n_:anon <urn:p> <urn:b> .";
    let receipt = import_rdf(
        &db,
        &before,
        Format::NTriples,
        text,
        None,
        "same-public",
        &CallCancel::default(),
    )
    .await
    .unwrap();
    let host = db.host();
    let journal = host
        .storage()
        .next_rdf_stated_commit(db.branch(), Some(before.snapshot.commit), receipt.commit)
        .await
        .unwrap()
        .unwrap();
    let link = &journal
        .members
        .iter()
        .find(|m| m.change.fact.predicate == PredId::new(3))
        .unwrap()
        .change
        .fact;
    let a = link.subject;
    let Value::Node(b) = link.object.decode(None).unwrap() else {
        panic!("expected resource")
    };
    let h = NodeId::Entity(EntityId::new(TENANT.0, 91).unwrap());
    let alias = NodeId::Entity(EntityId::new(TENANT.0, 92).unwrap());
    blank_node_control(&db, extra).await;
    let base = native(100, a, 6, EncodedValue::node(b), false, 0, Some(5));
    let mut delta = vec![base.clone()];
    if extra {
        delta.extend([
            native(101, a, 3, EncodedValue::node(h), true, 0, Some(10)),
            native(102, b, 4, EncodedValue::node(alias), true, 2, Some(8)),
            native(103, b, 2, EncodedValue::node(h), true, 0, None),
            native(104, h, 2, EncodedValue::node(b), true, 0, None),
            native(105, h, 6, EncodedValue::node(a), true, -5, Some(0)),
        ]);
        // Each hidden row is real and shares one (hidden) subject to keep
        // the independent high-privilege control within the normal budget.
        delta.extend((0..=CAP).map(|i| {
            native(
                1000 + i as u64,
                h,
                5,
                EncodedValue::int64(i as i64),
                true,
                0,
                None,
            )
        }));
    }
    let first = write(&db, delta).await;
    let mut shorter = base.clone();
    shorter.fact.valid = ValidInterval::new(TimestampNs(0), Some(TimestampNs(4))).unwrap();
    let second = write(&db, vec![shorter.clone()]).await;
    shorter.kind = ChangeKind::Retract;
    let third = write(&db, vec![shorter]).await;
    if extra {
        let branch = BranchName {
            tenant: TENANT,
            name: "other".into(),
        };
        host.catalog()
            .create_branch(db.branch(), &branch)
            .await
            .unwrap();
        drop(host);
        drop(db);
        // Use the actual store on the same path to verify both isolation controls.
        for (tenant, branch) in [(TENANT, "other"), (TenantId(8), "main")] {
            let other = Embedded::open(path, tenant, branch).await.unwrap();
            if tenant != TENANT {
                other
                    .define_schema(&schema(), SchemaEpoch(0))
                    .await
                    .unwrap();
            }
            let ctx = other
                .context("operator", "public", None, None)
                .await
                .unwrap();
            let input = b"<urn:other-scope> <urn:p> <urn:scope-visible> .";
            import_rdf(
                &other,
                &ctx,
                Format::NTriples,
                input,
                None,
                "other-scope",
                &CallCancel::default(),
            )
            .await
            .unwrap();
            let ctx = other
                .context("reader", "public", None, Some(TimestampNs(2)))
                .await
                .unwrap();
            let yes = sparql_bounded_with_view(
                &other,
                ctx,
                "ASK { <urn:other-scope> <urn:p> <urn:scope-visible> }",
                Default::default(),
                GovernanceView::AuthorizedDomain,
            )
            .await
            .unwrap();
            assert_eq!(yes["value"], true);
        }
    }
    [first, second, third]
}
#[test]
fn authorized_domain_has_identical_results_across_physical_budget() {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let (pa, pb) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let epochs = seed(pa.path(), false).await;
            assert_eq!(epochs, seed(pb.path(), true).await);
            let a = Embedded::open(pa.path(), TENANT, "main").await.unwrap();
            let b = Embedded::open(pb.path(), TENANT, "main").await.unwrap();
            let view = GovernanceView::AuthorizedDomain;
            let budget = ReasoningBudget {
                max_candidates: CAP,
                timeout: Duration::from_secs(30),
                ..Default::default()
            };
            let mut pairs = 0;
            for e in epochs {
                for time in [
                    None,
                    Some(0),
                    Some(2),
                    Some(4),
                    Some(5),
                    Some(7),
                    Some(8),
                    Some(10),
                ] {
                    let ctx = a
                        .context("reader", "public", Some(e), time.map(TimestampNs))
                        .await
                        .unwrap();
                    view_rounds::prepare(&a,&ctx,view,budget).await;
                    view_rounds::prepare(&b,&ctx,view,budget).await;
                    for fmt in [Format::NTriples, Format::Turtle, Format::JsonLd] {
                        let left =
                            export_rdf_bounded_with_view(&a, ctx.clone(), fmt, true, budget, view)
                                .await
                                .unwrap();
                        let right =
                            export_rdf_bounded_with_view(&b, ctx.clone(), fmt, true, budget, view)
                                .await
                                .unwrap();
                        assert!(left == right, "{fmt:?} {e:?} {time:?}");
                        assert!(!String::from_utf8_lossy(&left).contains("urn:secret"));
                        assert!(!String::from_utf8_lossy(&left).contains("urn:hidden:"));
                        pairs += 1;
                    }
                    for (i, q) in QUERIES.iter().enumerate() {
                        let left = sparql_bounded_with_view(&a, ctx.clone(), q, budget, view)
                            .await
                            .unwrap();
                        let right = sparql_bounded_with_view(&b, ctx.clone(), q, budget, view)
                            .await
                            .unwrap();
                        assert_eq!(
                            serde_json::to_vec(&left).unwrap(),
                            serde_json::to_vec(&right).unwrap(),
                            "{i} {e:?} {time:?}"
                        );
                        if i == 3 {
                            assert_eq!(left["value"], true);
                        }
                        pairs += 1;
                    }
                    println!(
                        "E={} valid={time:?} exports=3 queries=9 pairs=12 diff=0",
                        e.0
                    );
                }
            }
            let mut high = b
                .context("reader", "public", Some(epochs[0]), Some(TimestampNs(2)))
                .await
                .unwrap();
            let hidden = "SELECT ?s WHERE { ?s <urn:hidden:edge> <urn:hidden:target> }";
            let unknown = "SELECT ?s WHERE { ?s <urn:absent:edge> <urn:absent:target> }";
            let empty = sparql_bounded_with_view(&a, high.clone(), unknown, budget, view)
                .await
                .unwrap();
            assert!(empty["rows"].as_array().unwrap().is_empty());
            for db in [&a, &b] {
                for q in [hidden, unknown] {
                    assert_eq!(
                        sparql_bounded_with_view(db, high.clone(), q, budget, view)
                            .await
                            .unwrap(),
                        empty
                    );
                }
                for (epoch, end) in epochs.into_iter().zip([Some(5), Some(4), None]) {
                    let q = "ASK { <urn:a> <urn:expired> <urn:b> }";
                    let mut ctx = db.context("reader", "public", Some(epoch), None).await.unwrap();
                    let history = sparql_bounded_with_view(db, ctx.clone(), q, budget, view).await.unwrap();
                    let expected = end.into_iter().map(|t: i64| serde_json::json!({
                        "valid_start_ns":"0", "valid_end_ns":t.to_string()
                    })).collect::<Vec<_>>();
                    assert_eq!(history["intervals"], serde_json::json!(expected));
                    ctx.snapshot.valid_at = Some(TimestampNs(end.unwrap_or(0)));
                    assert_eq!(sparql_bounded_with_view(db, ctx, q, budget, view).await.unwrap()["value"], false);
                }
            }
            high.policy_tags.insert("secret".into());
            for (q, want) in [
                ("ASK { ?h <urn:secret> 2048 }", true),
                (
                    "ASK { ?h <urn:hidden:edge> <urn:hidden:target> FILTER(ISBLANK(?h)) }",
                    true,
                ),
                ("ASK { <urn:b> <urn:equality> ?h }", true),
                ("ASK { <urn:a> <urn:one> <urn:b> }", false),
                ("ASK { ?h <urn:derived> ?x }", true),
                ("ASK { <urn:other-scope> <urn:p> ?x }", false),
            ] {
                let v = sparql_bounded_with_view(&b, high.clone(), q, Default::default(), view)
                    .await
                    .unwrap();
                assert_eq!(v["value"], want, "{q}");
            }
            high.snapshot.valid_at = Some(TimestampNs(-2));
            assert_eq!(
                sparql_bounded_with_view(
                    &b,
                    high,
                    "ASK { ?h <urn:expired> <urn:a> }",
                    Default::default(),
                    view
                )
                .await
                .unwrap()["value"],
                true
            );
            assert_eq!(pairs, 288);
            println!("hidden_blank_privileged=1 hidden_or_unknown_public_controls=4 expired_history_and_point_controls=12");
            println!(
                "Q5 pairs={pairs} diff=0 hidden_flood={} request_candidate_limit={CAP}",
                CAP + 1
            );
        });
}

#[test]
fn cache_epoch_rotation_and_short_deadline() {
    use ontobase_cli_sdk::interop::{SparqlExecutionOptions, sparql_with_options};
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let [_, _, e] = seed(dir.path(), false).await;
            let db = Embedded::open(dir.path(), TENANT, "main").await.unwrap();
            let c = db
                .context("reader", "public", Some(e), Some(TimestampNs(2)))
                .await
                .unwrap();
            let view = GovernanceView::AuthorizedDomain;
            let clock = Arc::new(AtomicU64::new(10));
            let host = db.host();
            host.enable_view_cache(0, &c, ontobase_query::CacheMode::Projection, clock.clone())
                .unwrap();
            let ask = |at| {
                sparql_bounded_with_view(&db, at, QUERIES[1], ReasoningBudget::default(), view)
            };
            let control = ask(c.clone()).await.unwrap();
            assert_eq!(control, ask(c.clone()).await.unwrap());
            assert_eq!(host.view_cache_stats(0), (1, 1));
            for timeout in [
                Duration::ZERO,
                Duration::from_secs(61),
                Duration::from_nanos(1),
            ] {
                assert!(
                    sparql_with_options(
                        &db,
                        c.clone(),
                        QUERIES[0],
                        Default::default(),
                        view,
                        SparqlExecutionOptions { timeout }
                    )
                    .await
                    .is_err()
                );
            }
            let h = NodeId::Entity(EntityId::new(TENANT.0, 123).unwrap());
            let next = write(
                &db,
                vec![native(50000, h, 5, EncodedValue::int64(1), true, 0, None)],
            )
            .await;
            db.wait(next, Duration::from_secs(30)).await.unwrap();
            let mut new = c.clone();
            new.snapshot.commit = next;
            assert_eq!(control, ask(new.clone()).await.unwrap());
            assert_eq!(host.view_cache_stats(0).1, 2);
            let mut other = c.clone();
            other.policy_tags.insert("secret".into());
            let prior = host.view_cache_stats(0);
            ask(other).await.unwrap();
            assert_eq!(prior, host.view_cache_stats(0));
            let session = db.session_with_view(new.clone(), view).await.unwrap();
            assert_eq!(host.view_cache_stats(0).1, 3);
            clock.fetch_add(1, Ordering::AcqRel);
            assert!(matches!(
                session.alias_facts(h).await,
                Err(Error::PermissionDenied)
            ));
            let prior = host.view_cache_stats(0);
            assert_eq!(control, ask(new).await.unwrap());
            assert_eq!(prior, host.view_cache_stats(0));
        });
}
