use futures_util::TryStreamExt;
use ontobase_cli_sdk::{
    Embedded,
    language::{self, Dialect},
    wire::node_hex,
};
use ontobase_id::{ConceptId, EntityId};
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_query::{
    QueryRelation,
    join::JoinOptions,
    planner::{Pattern, Slot, Template},
};
use ontobase_traits::*;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

const TENANT: TenantId = TenantId(41);
fn node(n: u64) -> NodeId {
    NodeId::Entity(EntityId::new(TENANT.0, n).unwrap())
}
fn fact(
    id: u64,
    subject: NodeId,
    p: u32,
    object: EncodedValue,
    start: i64,
    end: i64,
    secret: bool,
) -> FactChange {
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(TENANT.0, id).unwrap(),
                tenant: TENANT,
                namespace: "default".into(),
                kind: FactKind::Stated,
                trust: TrustTier::UserDirect,
                policy_tags: Arc::new(if secret {
                    ["staff".into()].into()
                } else {
                    PolicyTagSet::new()
                }),
            },
            subject,
            predicate: PredId::new(p),
            object,
            valid: ValidInterval::new(TimestampNs(start), Some(TimestampNs(end))).unwrap(),
            props_ref: None,
            confidence: Confidence::ONE,
        },
    }
}
async fn write(db: &Embedded, changes: Vec<FactChange>) -> CommitEpoch {
    db.write(
        WriteBatch {
            changes,
            ..Default::default()
        },
        MediaBatch::default(),
        None,
    )
    .await
    .unwrap()
}
fn model() -> OntologyDefinition {
    let mut m = OntologyDefinition::new(1, 1);
    let class = ConceptId::new(TENANT.0, 1).unwrap();
    m.tbox
        .classes
        .insert(u64::from_be_bytes(class.to_be_bytes()), "Person".into());
    for (id, name, ty) in [
        (2, "knows", Datatype::Node),
        (3, "name", Datatype::Utf8),
        (4, "scores", Datatype::Float64),
        (5, "balance", Datatype::Decimal128 { scale: 2 }),
        (6, "reading", Datatype::Float64),
    ] {
        m.tbox.predicates.insert(
            id,
            Property {
                name: name.into(),
                datatype: ty,
                domain: None,
                range: None,
            },
        );
    }
    m.rbox.functional.extend([3, 5, 6]);
    m
}

#[test]
fn pgq_gql_and_native_join_agree_on_cross_segment_l0_bags_and_authorized_history() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(check_graph());
}

#[test]
fn bounded_reachability_uses_authorized_witnesses_at_every_hop() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(check_reachability());
}
async fn check_reachability() {
    let dir = tempfile::tempdir().unwrap();
    let db = Embedded::open(dir.path(), TENANT, "main").await.unwrap();
    db.define_schema(&model(), SchemaEpoch(0)).await.unwrap();
    let edges = [
        (1, 2, 0, 12, false),
        (2, 3, 4, 8, false),
        (3, 1, 4, 6, false),
        (1, 4, 1, 10, true),
        (4, 5, 0, 10, false),
        (2, 6, 15, 20, false),
        (1, 7, 4, 9, false),
        (7, 3, 4, 8, false),
        (8, 9, 0, 20, true),
    ];
    let head = write(
        &db,
        edges
            .into_iter()
            .enumerate()
            .map(|(i, (a, b, s, e, secret))| {
                fact(
                    i as u64 + 1,
                    node(a),
                    2,
                    EncodedValue::node(node(b)),
                    s,
                    e,
                    secret,
                )
            })
            .collect(),
    )
    .await;
    let ctx = db
        .context("reader", "default", Some(head), None)
        .await
        .unwrap();
    let params = BTreeMap::from([("anchor".into(), json!(node_hex(node(1))))]);
    let gql = "MATCH (a)-[:knows*2..2]->(b) WHERE a=$anchor RETURN b ORDER BY b";
    let pgq = "SELECT * FROM GRAPH_TABLE(g MATCH (a)-[:knows*2..2]->(b) WHERE a=$anchor COLUMNS(b)) ORDER BY b";
    let result = db
        .query(ctx.clone(), Dialect::Gql, gql, &params)
        .await
        .unwrap();
    assert_eq!(
        result,
        db.query(ctx.clone(), Dialect::Pgq, pgq, &params)
            .await
            .unwrap()
    );
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0].values, [json!(node_hex(node(3)))]);
    assert_eq!(
        (
            &*result.rows[0].valid_start_ns,
            result.rows[0].valid_end_ns.as_deref()
        ),
        ("4", Some("8"))
    );
    let cycle = db
        .query(
            ctx.clone(),
            Dialect::Gql,
            &gql.replace("2..2", "3..3"),
            &params,
        )
        .await
        .unwrap();
    assert_eq!(cycle.rows[0].values, [json!(node_hex(node(1)))]);
    assert_eq!(cycle.rows[0].valid_end_ns.as_deref(), Some("6"));
    let right_anchor = BTreeMap::from([("anchor".into(), json!(node_hex(node(3))))]);
    let reverse = db
        .query(
            ctx.clone(),
            Dialect::Gql,
            "MATCH (b)<-[:knows*2..2]-(a) WHERE b=$anchor RETURN a",
            &right_anchor,
        )
        .await
        .unwrap();
    assert_eq!(reverse.rows[0].values, [json!(node_hex(node(1)))]);
    let mut point = ctx.clone();
    point.snapshot.valid_at = Some(TimestampNs(5));
    let eight = db
        .query(point, Dialect::Gql, &gql.replace("2..2", "8..8"), &params)
        .await
        .unwrap();
    assert!(
        eight
            .rows
            .iter()
            .any(|r| r.values == [json!(node_hex(node(3)))])
    );
    let zero = gql.replace("2..2", "0..0");
    assert!(
        !db.query(ctx.clone(), Dialect::Gql, &zero, &params)
            .await
            .unwrap()
            .rows
            .is_empty()
    );
    let hidden = BTreeMap::from([("anchor".into(), json!(node_hex(node(8))))]);
    assert!(
        db.query(ctx.clone(), Dialect::Gql, &zero, &hidden)
            .await
            .unwrap()
            .rows
            .is_empty()
    );
    let session = db.session(ctx.clone()).await.unwrap();
    let tiny = JoinOptions {
        max_visits: 1,
        ..Default::default()
    };
    assert_eq!(
        language::execute(&db.host(), &session, Dialect::Gql, gql, &params, tiny)
            .await
            .unwrap_err()
            .code(),
        "BudgetExceeded"
    );
    for q in [
        gql.replace("2..2", "1..9"),
        gql.replace("2..2", "1..$n"),
        gql.replace("2..2", ""),
        gql.replace("[:knows", "[p:knows"),
    ] {
        let err = language::execute(
            &db.host(),
            &session,
            Dialect::Gql,
            &q,
            &params,
            Default::default(),
        )
        .await
        .unwrap_err();
        assert!(err.span.is_some());
        assert_eq!(err.code(), "UnsupportedFeature");
    }
}

#[test]
fn explain_hidden_and_uninterned_long_literals_have_identical_history_and_point_results() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(compare_explanations());
}

#[test]
fn empty_database_reports_unsupported_syntax_before_waiting_for_entailment() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let db = Embedded::open(dir.path(), TENANT, "main").await.unwrap();
            let ctx = db.context("operator", "default", None, None).await.unwrap();
            let params = BTreeMap::new();
            let query = db.query(
                ctx,
                Dialect::Gql,
                "  OPTIONAL MATCH (a)-[:knows]->(b) RETURN b",
                &params,
            );
            let err = tokio::time::timeout(std::time::Duration::from_secs(1), query)
                .await
                .expect("syntax diagnostics must not wait for a reasoning watermark")
                .unwrap_err();
            let ontobase_cli_sdk::QueryFailure::Language(err) = err else {
                panic!("expected a language diagnostic, got {err}");
            };
            assert_eq!(err.code(), "UnsupportedFeature");
            assert_eq!(err.dialect, Some(Dialect::Gql));
            assert_eq!(err.feature.as_deref(), Some("OPTIONAL"));
            assert_eq!(err.span.map(|s| (s.start, s.end)), Some((2, 10)));
        });
}

#[test]
fn schema_installation_rejects_the_empty_program_and_preserves_published_history() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(check_schema_history());
}

async fn check_schema_history() {
    use ontobase_cli_sdk::QueryFailure;
    let dir = tempfile::tempdir().unwrap();
    let db = Embedded::open(dir.path(), TENANT, "main").await.unwrap();
    let empty = db.context("operator", "default", None, None).await.unwrap();
    let first = db.define_schema(&model(), SchemaEpoch(0)).await.unwrap();
    let query = "MATCH (a)-[:knows]->(b) RETURN b";
    let params = BTreeMap::new();
    let err = db
        .query(empty, Dialect::Gql, query, &params)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            QueryFailure::Engine(Error::InvalidInput {
                field: "query snapshot",
                ..
            })
        ),
        "{err}"
    );
    let prior = db
        .context("operator", "default", Some(first), None)
        .await
        .unwrap();
    let next = write(
        &db,
        vec![fact(
            1,
            node(1),
            2,
            EncodedValue::node(node(2)),
            0,
            10,
            false,
        )],
    )
    .await;
    let mut replacement = model();
    replacement.epoch += 1;
    assert!(matches!(
        db.define_schema(&replacement, SchemaEpoch(1)).await,
        Err(Error::Unsupported {
            operation: "in-place reasoning program migration"
        })
    ));
    assert!(
        db.query(prior, Dialect::Gql, query, &params)
            .await
            .unwrap()
            .rows
            .is_empty()
    );
    let latest = db.context("operator", "default", None, None).await.unwrap();
    assert_eq!(latest.snapshot.commit, next);
    assert_eq!(
        db.query(latest, Dialect::Gql, query, &params)
            .await
            .unwrap()
            .rows
            .len(),
        1
    );
}

async fn compare_explanations() {
    use ontobase_cli_sdk::{
        binding::{Binding, Request},
        mcp::CallCancel,
    };
    const TERM: &str = "a long private spelling";
    let mut responses = Vec::new();
    for private in [TERM, "other private spelling"] {
        let dir = tempfile::tempdir().unwrap();
        let (prior, after) = {
            let db = Embedded::open(dir.path(), TENANT, "main").await.unwrap();
            let prior = db.define_schema(&model(), SchemaEpoch(0)).await.unwrap();
            let slot = db
                .host()
                .storage()
                .intern_text(db.branch(), private)
                .await
                .unwrap();
            let after = write(
                &db,
                vec![fact(
                    11,
                    node(1),
                    3,
                    EncodedValue::dict_ref(slot),
                    0,
                    10,
                    true,
                )],
            )
            .await;
            (prior, after)
        };
        let binding = Binding::open(
            dir.path(),
            TENANT.0,
            "main",
            "reader".into(),
            "default".into(),
        )
        .await
        .unwrap();
        let caller = binding.caller(false).unwrap();
        for commit in [prior, after] {
            let request = |object| Request::Explain {
                commit: commit.0,
                valid_at: 2,
                subject: node_hex(node(1)),
                predicate: "00000003".to_string(),
                object,
                top_k: 5,
            };

            let cancel = CallCancel::default();
            let answer = binding
                .execute(&caller, request(json!({"text":TERM})), &cancel)
                .await
                .unwrap();
            responses.push(answer);
            let error = binding
                .execute(&caller, request(json!({"text":false})), &cancel)
                .await
                .unwrap_err();
            assert_eq!(error["code"], "InvalidInput");
        }
    }
    assert_eq!(responses, vec![Value::Null; 4]);
}

async fn check_graph() {
    let temp = tempfile::tempdir().unwrap();
    let db = Embedded::open(temp.path(), TENANT, "main").await.unwrap();
    db.define_schema(&model(), SchemaEpoch(0)).await.unwrap();
    let (a, b, c) = (node(1), node(2), node(3));
    let class = NodeId::Concept(ConceptId::new(TENANT.0, 1).unwrap());
    write(
        &db,
        vec![
            fact(1, a, 2, EncodedValue::node(b), 0, 10, false),
            fact(2, a, 1, EncodedValue::node(class), 0, 10, false),
            fact(6, node(9), 2, EncodedValue::node(b), 0, 10, false),
        ],
    )
    .await;
    let host = db.host();
    let published = host
        .storage()
        .compact(db.branch(), Default::default())
        .await
        .unwrap()
        .snapshot;
    host.reasoner()
        .submit_committed(db.branch(), published.commit)
        .await
        .unwrap();
    let e = write(
        &db,
        vec![
            fact(3, b, 2, EncodedValue::node(c), 0, 10, false),
            fact(
                4,
                c,
                3,
                EncodedValue::inline_text("Ada").unwrap(),
                5,
                9,
                false,
            ),
        ],
    )
    .await;
    let history = db
        .context("operator", "default", Some(e), None)
        .await
        .unwrap();
    let session = db.session(history.clone()).await.unwrap();
    let params = BTreeMap::from([("who".to_string(), json!(node_hex(a)))]);
    let gql = "MATCH (a:Person)-[e:knows]->(b)-[:knows]->(c) WHERE a = $who RETURN c.name AS dst, e ORDER BY dst LIMIT 10";
    let pgq = "SELECT dst, e FROM GRAPH_TABLE(g MATCH (c)<-[:knows]-(b)<-[e:knows]-(a:Person) WHERE a = :who COLUMNS (c.name AS dst, e)) ORDER BY dst FETCH FIRST 10 ROWS ONLY";
    let rows = db
        .query(history.clone(), Dialect::Gql, gql, &params)
        .await
        .unwrap();
    let reversed = db
        .query(history.clone(), Dialect::Pgq, pgq, &params)
        .await
        .unwrap();
    assert_eq!(rows.columns, reversed.columns);
    let view = |r: &language::QueryResult| {
        r.rows
            .iter()
            .map(|r| {
                (
                    r.values.clone(),
                    r.valid_start_ns.clone(),
                    r.valid_end_ns.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(view(&rows), view(&reversed));
    let spans = rows
        .rows
        .iter()
        .map(|r| {
            (
                r.valid_start_ns.as_str(),
                r.valid_end_ns.as_deref().unwrap(),
                &r.values[0],
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        spans,
        [
            ("0", "5", &Value::Null),
            ("9", "10", &Value::Null),
            ("5", "9", &json!("Ada"))
        ]
    );
    assert!(
        rows.rows
            .iter()
            .all(|r| r.trust == "user_direct" && r.witnesses.len() >= 3)
    );
    let template = Template::new(vec![
        Pattern {
            subject: Slot::Param(0),
            predicate: PredId::new(2),
            object: Slot::Var(1),
        },
        Pattern {
            subject: Slot::Var(1),
            predicate: PredId::new(2),
            object: Slot::Var(2),
        },
    ])
    .unwrap();
    let prepared = session.prepare(&template, &[]).unwrap();
    let native = session
        .execute(
            &prepared,
            &[EncodedValue::node(a)],
            QueryRelation::Ontology,
            JoinOptions::default(),
        )
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    let language = db
        .query(
            history,
            Dialect::Gql,
            "MATCH (a)-[:knows]->(b)-[:knows]->(c) WHERE a=$who RETURN c",
            &params,
        )
        .await
        .unwrap();
    assert_eq!(
        language.rows.len(),
        native.iter().map(|b| b.num_rows()).sum::<usize>()
    );
    assert_eq!(language.rows[0].values, [json!(node_hex(c))]);
    let many = db
        .context("operator", "default", Some(e), None)
        .await
        .unwrap();
    let bag = db
        .query(
            many.clone(),
            Dialect::Gql,
            "MATCH (x)-[:knows]->(b)-[:knows]->(c) RETURN c",
            &BTreeMap::new(),
        )
        .await
        .unwrap();
    assert_eq!(bag.rows.len(), 2);
    assert_eq!(bag.rows[0].values, bag.rows[1].values);
    assert_ne!(bag.rows[0].witnesses, bag.rows[1].witnesses);
    let self_edges = db
        .query(
            many.clone(),
            Dialect::Gql,
            "MATCH (a)-[:knows]->(a) RETURN a",
            &BTreeMap::new(),
        )
        .await
        .unwrap();
    assert!(self_edges.rows.is_empty());
    let outer=db.query(many,Dialect::Pgq,"SELECT name FROM GRAPH_TABLE(g MATCH (a)-[:knows]->(b) COLUMNS (b.name AS name)) WHERE name=:n ORDER BY name",
                    &BTreeMap::from([("n".to_string(),json!("Ada"))])).await.unwrap();
    assert_eq!(outer.rows.len(), 1);
    assert_eq!(outer.rows[0].valid_start_ns, "5");
    let hidden = write(
        &db,
        vec![fact(
            5,
            c,
            3,
            EncodedValue::inline_text("secret").unwrap(),
            2,
            4,
            true,
        )],
    )
    .await;
    let ctx = db
        .context("operator", "default", Some(hidden), None)
        .await
        .unwrap();
    assert_eq!(
        rows,
        db.query(ctx, Dialect::Gql, gql, &params).await.unwrap()
    );
    for (t, expected) in [
        (0, Value::Null),
        (2, Value::Null),
        (4, Value::Null),
        (5, json!("Ada")),
        (8, json!("Ada")),
        (9, Value::Null),
    ] {
        let ctx = db
            .context("operator", "default", Some(hidden), Some(TimestampNs(t)))
            .await
            .unwrap();
        assert_eq!(
            db.query(ctx, Dialect::Gql, gql, &params)
                .await
                .unwrap()
                .rows[0]
                .values[0],
            expected
        );
    }
    let ctx = db
        .context("operator", "default", Some(hidden), Some(TimestampNs(10)))
        .await
        .unwrap();
    assert!(
        db.query(ctx, Dialect::Gql, gql, &params)
            .await
            .unwrap()
            .rows
            .is_empty()
    );
    let outside = write(
        &db,
        vec![fact(
            7,
            c,
            6,
            EncodedValue::float64(f64::INFINITY),
            10,
            20,
            false,
        )],
    )
    .await;
    let ctx = db
        .context("operator", "default", Some(outside), None)
        .await
        .unwrap();
    let projected = db
        .query(
            ctx,
            Dialect::Gql,
            "MATCH (a)-[:knows]->(b)-[:knows]->(c) WHERE a=$who RETURN c.reading",
            &params,
        )
        .await
        .unwrap();
    assert_eq!(projected.rows.len(), 1);
    assert_eq!(projected.rows[0].values, [Value::Null]);
    let options = JoinOptions {
        max_visits: 0,
        ..Default::default()
    };
    let exhausted = language::execute(&host, &session, Dialect::Gql, gql, &params, options)
        .await
        .unwrap_err();
    assert_eq!(exhausted.code(), "BudgetExceeded");
}
