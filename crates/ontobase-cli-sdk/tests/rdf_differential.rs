//! Independent interval-bag oracle over scans of the real Native QuerySession.
#[path = "rdf_differential/contest.rs"]
mod contest;

mod view_rounds;
use arrow::array::{Array, BinaryArray, Int64Array, UInt64Array};
use futures_util::TryStreamExt;
use ontobase_cli_sdk::{
    Embedded,
    interop::{InteropError, import_rdf, sparql_bounded_with_view, sparql_with_view},
    language::Dialect,
    mcp::CallCancel,
    rdf::Format,
    wire::node_hex,
};
use ontobase_id::Value;
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_query::{
    QueryRelation, QuerySession,
    planner::{Pattern, Slot, Template},
};
use ontobase_traits::*;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const P: u32 = 2;
const RATING: u32 = 3;
const MARK: u32 = 4;
const ALT: u32 = 5;
const TENANT: TenantId = TenantId(41);
const TIMES: [Option<i64>; 8] = [
    None,
    Some(0),
    Some(2),
    Some(4),
    Some(5),
    Some(7),
    Some(8),
    Some(10),
];

fn schema() -> OntologyDefinition {
    let mut m = OntologyDefinition::new(1, 1);
    for (id, name, datatype) in [
        (P, "knows", Datatype::Node),
        (RATING, "rating", Datatype::Int64),
        (MARK, "mark", Datatype::Int64),
        (ALT, "alternate", Datatype::Node),
    ] {
        m.tbox.predicates.insert(
            id,
            Property {
                name: name.into(),
                datatype,
                domain: None,
                range: None,
            },
        );
    }
    m.rbox.functional.insert(RATING);
    m.rbox.subproperty.push((ALT, P));
    m
}
fn iri(name: &str) -> String {
    format!(
        "urn:ontobase:schema:v1:predicate:{}",
        name.as_bytes()
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<String>()
    )
}
fn fact(
    id: u64,
    s: NodeId,
    p: u32,
    o: EncodedValue,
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
                    Default::default()
                }),
            },
            subject: s,
            predicate: PredId::new(p),
            object: o,
            valid: ValidInterval::new(TimestampNs(start), Some(TimestampNs(end))).unwrap(),
            confidence: Confidence::ONE,
            props_ref: None,
        },
    }
}
async fn write(db: &Embedded, changes: Vec<FactChange>) -> CommitEpoch {
    db.write(
        WriteBatch {
            changes,
            ..Default::default()
        },
        Default::default(),
        None,
    )
    .await
    .unwrap()
}
#[derive(Clone, Debug)]
struct TripleRow {
    s: String,
    p: u32,
    o: String,
    id: String,
    lo: i64,
    hi: Option<i64>,
}
impl TripleRow {
    fn at(&self, t: i64) -> bool {
        self.lo <= t && self.hi.is_none_or(|end| t < end)
    }
}
async fn raw_scan(session: &QuerySession, p: u32) -> Vec<TripleRow> {
    let t = Template::new(vec![Pattern {
        subject: Slot::Var(0),
        predicate: PredId::new(p),
        object: Slot::Var(1),
    }])
    .unwrap();
    let plan = session.prepare(&t, &[]).unwrap();
    let batches = session
        .execute(&plan, &[], QueryRelation::Ontology, Default::default())
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    let mut rows = vec![];
    for b in batches {
        let s = b["v0"].as_any().downcast_ref::<BinaryArray>().unwrap();
        let o = b["v1"].as_any().downcast_ref::<BinaryArray>().unwrap();
        let ids = b["fact_id_0"]
            .as_any()
            .downcast_ref::<UInt64Array>()
            .unwrap();
        let lo = b["valid_start_ns"]
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        let hi = b["valid_end_ns"]
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        for i in 0..b.num_rows() {
            let obj = EncodedValue::from_bytes(o.value(i)).unwrap();
            let obj = match obj.decode(None).unwrap() {
                Value::Node(n) => node_hex(n),
                Value::Int64(x) => x.to_string(),
                v => panic!("{v:?}"),
            };
            rows.push(TripleRow {
                s: node_hex(NodeId::from_be_bytes(s.value(i).try_into().unwrap()).unwrap()),
                p,
                o: obj,
                id: format!("{:016x}", ids.value(i)),
                lo: lo.value(i),
                hi: (!hi.is_null(i)).then(|| hi.value(i)),
            });
        }
    }
    rows
}
async fn setup(db: &Embedded) -> (Vec<NodeId>, [CommitEpoch; 3]) {
    db.define_schema(&schema(), SchemaEpoch(0)).await.unwrap();
    let seed = (1..=4)
        .map(|i| {
            format!(
                "<urn:q1:n{i}> <{}> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
                iri("mark")
            )
        })
        .collect::<String>();
    let ctx = db.context("operator", "default", None, None).await.unwrap();
    import_rdf(
        db,
        &ctx,
        Format::NTriples,
        seed.as_bytes(),
        None,
        "q1-names",
        &CallCancel::default(),
    )
    .await
    .unwrap();
    let owner = db.context("operator", "default", None, None).await.unwrap();
    let sess = db.session(owner).await.unwrap();
    let mut marks = raw_scan(&sess, MARK).await;
    marks.sort_by_key(|r| r.o.clone());
    let n: Vec<_> = marks
        .iter()
        .map(|r| {
            NodeId::from_be_bytes(u64::from_str_radix(&r.s, 16).unwrap().to_be_bytes()).unwrap()
        })
        .collect();
    assert_eq!(n.len(), 4);
    let obj = EncodedValue::node;
    let mut old = fact(10, n[0], P, obj(n[1]), 0, 10, false);
    let e1 = write(
        db,
        vec![
            old.clone(),
            fact(11, n[1], P, obj(n[0]), 2, 8, false),
            fact(12, n[2], P, obj(n[2]), 4, 8, false),
            fact(13, n[0], P, obj(n[3]), 5, 10, true),
            fact(14, n[1], RATING, EncodedValue::int64(7), 2, 8, false),
        ],
    )
    .await;
    old.fact.valid = ValidInterval::new(TimestampNs(0), Some(TimestampNs(4))).unwrap();
    let mut alternative = fact(15, n[0], ALT, obj(n[1]), 4, 7, false);
    let e2 = write(db, vec![old, alternative.clone()]).await;
    alternative.kind = ChangeKind::Retract;
    let e3 = write(db, vec![alternative]).await;
    (n, [e1, e2, e3])
}
struct Form {
    pattern: &'static str,
    condition: &'static str,
    projection: &'static str,
    sparql: String,
}
fn forms() -> Vec<Form> {
    let p = format!("<{}>", iri("knows"));
    let score = format!("<{}>", iri("rating"));
    let a = "<urn:q1:n1>";
    [
        ("(a)-[:knows]->(b)", "a=$anchor", "b", format!("{a} {p} ?x")),
        (
            "(a)<-[:knows]-(b)",
            "a=$anchor",
            "b",
            format!("{a} ^{p} ?x"),
        ),
        (
            "(a)-[:knows]->(b)-[:knows]->(c)",
            "a=$anchor",
            "c",
            format!("{a} {p} ?middle . ?middle {p} ?x"),
        ),
        ("(b)-[:knows]->(b)", "", "b", format!("?x {p} ?x")),
        (
            "(a)-[:knows]->(b)",
            "a=$anchor AND b.rating=$score",
            "b.rating",
            format!("{a} {p} ?b . ?b {score} ?x . FILTER (?x = 7)"),
        ),
        (
            "(a)-[:knows*2..2]->(b)",
            "a=$anchor",
            "b",
            format!("{a} {p}{{2,2}} ?x"),
        ),
        (
            "(a)-[:knows*0..0]->(b)",
            "a=$anchor",
            "b",
            format!("{a} {p}{{0,0}} ?x"),
        ),
        (
            "(a)-[:knows*1..8]->(b)",
            "a=$anchor",
            "b",
            format!("{a} {p}{{1,8}} ?x"),
        ),
    ]
    .into_iter()
    .map(|(pattern, condition, projection, sparql)| Form {
        pattern,
        condition,
        projection,
        sparql: format!("SELECT ?x WHERE {{ {sparql} . }}"),
    })
    .collect()
}

#[derive(Debug)]
struct Observation {
    value: String,
    start: i64,
    end: Option<i64>,
    ids: BTreeSet<String>,
}
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Answer {
    value: String,
    ids: BTreeSet<String>,
}
fn projection(template: usize, rows: &[&TripleRow], a: &str) -> Vec<Answer> {
    let e: Vec<_> = rows.iter().copied().filter(|r| r.p == P).collect();
    let mut out = vec![];
    let mut emit = |value: &str, sources: Vec<&TripleRow>| {
        out.push(Answer {
            value: value.into(),
            ids: sources.into_iter().map(|r| r.id.clone()).collect(),
        })
    };
    match template {
        0 => {
            for r in &e {
                if r.s == a {
                    emit(&r.o, vec![r]);
                }
            }
        }
        1 => {
            for r in &e {
                if r.o == a {
                    emit(&r.s, vec![r]);
                }
            }
        }
        2 => {
            for x in &e {
                if x.s == a {
                    for y in &e {
                        if y.s == x.o {
                            emit(&y.o, vec![x, y]);
                        }
                    }
                }
            }
        }
        3 => {
            for r in &e {
                if r.s == r.o {
                    emit(&r.s, vec![r]);
                }
            }
        }
        4 => {
            for x in &e {
                if x.s == a {
                    for y in rows {
                        if y.p == RATING && x.o == y.s && y.o == "7" {
                            emit(&y.o, vec![x, y]);
                        }
                    }
                }
            }
        }
        5..=7 => {
            let (min, max) = match template {
                5 => (2, 2),
                6 => (0, 0),
                _ => (1, 8),
            };
            let mut wave = BTreeSet::from([a.to_owned()]);
            let mut found = BTreeSet::new();
            if min == 0 && rows.iter().any(|r| r.s == a || r.o == a) {
                found.insert(a.to_owned());
            }
            for depth in 1..=max {
                wave = e
                    .iter()
                    .filter(|r| wave.contains(&r.s))
                    .map(|r| r.o.clone())
                    .collect();
                if depth >= min {
                    found.extend(wave.iter().cloned());
                }
            }
            for v in found {
                emit(&v, vec![]);
            }
        }
        _ => unreachable!(),
    }
    out.sort();
    out
}
fn compare(
    template: usize,
    oracle: &[TripleRow],
    output: &[Observation],
    anchor: &str,
    point: Option<i64>,
    label: &str,
) {
    let mut cuts = BTreeSet::from([i64::MIN]);
    for r in oracle {
        cuts.insert(r.lo);
        cuts.extend(r.hi);
    }
    for r in output {
        assert!(r.end.is_none_or(|t| t > r.start));
        cuts.insert(r.start);
        cuts.extend(r.end);
    }
    if let Some(t) = point {
        cuts = BTreeSet::from([t]);
    }
    for t in cuts {
        let live = oracle.iter().filter(|r| r.at(t)).collect::<Vec<_>>();
        let expected = projection(template, &live, anchor);
        let mut actual = vec![];
        for r in output
            .iter()
            .filter(|r| r.start <= t && r.end.is_none_or(|end| t < end))
        {
            assert!(
                !r.ids.is_empty() && r.ids.iter().all(|id| live.iter().any(|s| s.id == *id)),
                "{label} t={t} ungrounded {r:?}"
            );
            if template >= 5 {
                let witness_rows: Vec<_> = live
                    .iter()
                    .copied()
                    .filter(|s| r.ids.contains(&s.id))
                    .collect();
                assert!(
                    projection(template, &witness_rows, anchor)
                        .iter()
                        .any(|end| end.value == r.value),
                    "{label} t={t} witnesses do not establish the endpoint: {r:?}"
                );
                if template == 6 {
                    assert!(witness_rows.iter().all(|s| s.s == anchor || s.o == anchor));
                }
            }
            actual.push(Answer {
                value: r.value.clone(),
                ids: if template >= 5 {
                    BTreeSet::new()
                } else {
                    r.ids.clone()
                },
            });
        }
        actual.sort();
        assert_eq!(actual, expected, "{label} t={t}");
    }
}

fn fixture_truth(rows: &[TripleRow], stage: usize, staff: bool, point: Option<i64>) {
    let mut cut = BTreeSet::from([i64::MIN, 0, 2, 4, 5, 7, 8, 10]);
    for r in rows {
        cut.insert(r.lo);
        cut.extend(r.hi);
    }
    if let Some(at) = point {
        cut = BTreeSet::from([at]);
    }
    for at in cut {
        let mut want = vec![];
        for (id, lo, hi, allowed) in [
            (10, 0, if stage == 0 { 10 } else { 4 }, true),
            (11, 2, 8, true),
            (12, 4, 8, true),
            (13, 5, 10, staff),
            (15, 4, 7, stage == 1),
        ] {
            if allowed && lo <= at && at < hi {
                want.push(format!(
                    "{:016x}",
                    u64::from_be_bytes(FactId::new(TENANT.0, id).unwrap().to_be_bytes())
                ));
            }
        }
        let mut found = rows
            .iter()
            .filter(|r| r.p == P && r.at(at))
            .map(|r| r.id.clone())
            .collect::<Vec<_>>();
        want.sort();
        found.sort();
        assert_eq!(
            found, want,
            "native fixture oracle stage={stage} t={at} staff={staff}"
        );
    }
}
#[test]
fn q1_real_four_entry_temporal_matrix() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let db = Embedded::open(dir.path(), TENANT, "main").await.unwrap();
            let (nodes, epochs) = setup(&db).await;
            let a = node_hex(nodes[0]);
            let forms = forms();
            for view in [GovernanceView::Global, GovernanceView::AuthorizedDomain] {
                let mut units = 0;
                for (stage,epoch) in epochs.into_iter().enumerate() {
                    for staff in [false, true] {
                        for at in TIMES {
                            let mut ctx = db
                                .context("reader", "default", Some(epoch), at.map(TimestampNs))
                                .await
                                .unwrap();
                            if staff {
                                ctx.policy_tags.insert("staff".into());
                            }
                            view_rounds::prepare(&db,&ctx,view,Default::default()).await;
                            let session = db.session_with_view(ctx.clone(), view).await.unwrap();
                            for (i, f) in forms.iter().enumerate() {
                                let mut oracle = Vec::new();
                                for role in [P, RATING, MARK, ALT] {
                                    oracle.extend(raw_scan(&session, role).await);
                                }
                                fixture_truth(&oracle,stage,staff,at);
                                let mut params = BTreeMap::new();
                                if f.condition.contains("$anchor") {
                                    params.insert("anchor".into(), json!(a));
                                }
                                if f.condition.contains("$score") {
                                    params.insert("score".into(), json!("7"));
                                }
                                let cond = if f.condition.is_empty() {
                                    String::new()
                                } else {
                                    format!(" WHERE {}", f.condition)
                                };
                                let pgq = format!(
                                    "SELECT * FROM GRAPH_TABLE(g MATCH {}{cond} COLUMNS({} AS x))",
                                    f.pattern, f.projection
                                );
                                let gql = format!(
                                    "MATCH {}{cond} RETURN {} AS x",
                                    f.pattern, f.projection
                                );
                                let label = format!(
                                    "Q1/{} {view:?} E={} staff={staff} at={at:?}",
                                    i + 1,
                                    epoch.0
                                );
                                for (dialect, text) in [(Dialect::Pgq, &pgq), (Dialect::Gql, &gql)]
                                {
                                    let result = db
                                        .query_with_view(ctx.clone(), dialect, text, &params, view)
                                        .await
                                        .unwrap_or_else(|e| panic!("{label} {text}: {e}"));
                                    let converted = result
                                        .rows
                                        .into_iter()
                                        .map(|r| Observation {
                                            value: r.values[0].as_str().unwrap().to_owned(),
                                            start: r.valid_start_ns.parse().unwrap(),
                                            end: r.valid_end_ns.map(|s| s.parse().unwrap()),
                                            ids: r
                                                .witnesses
                                                .into_iter()
                                                .map(|w| w.fact_id)
                                                .collect(),
                                        })
                                        .collect::<Vec<_>>();
                                    compare(i, &oracle, &converted, &a, at, &label);
                                }
                                let result = sparql_with_view(&db, ctx.clone(), &f.sparql, view)
                                    .await
                                    .unwrap_or_else(|e| panic!("{label} {}: {e}", f.sparql));
                                let converted = result["rows"]
                                    .as_array()
                                    .unwrap()
                                    .iter()
                                    .map(|r| {
                                        let value = &r["bindings"]["x"];
                                        let value = if let Some(iri) = value["iri"].as_str() {
                                            let j = iri
                                                .strip_prefix("urn:q1:n")
                                                .unwrap()
                                                .parse::<usize>()
                                                .unwrap();
                                            node_hex(nodes[j - 1])
                                        } else {
                                            value["literal"]["lexical"].as_str().unwrap().to_owned()
                                        };
                                        Observation {
                                            value,
                                            start: r["valid_start_ns"]
                                                .as_str()
                                                .unwrap()
                                                .parse()
                                                .unwrap(),
                                            end: r["valid_end_ns"]
                                                .as_str()
                                                .map(|s| s.parse().unwrap()),
                                            ids: r["witnesses"]
                                                .as_array()
                                                .unwrap()
                                                .iter()
                                                .map(|w| w["fact_id"].as_str().unwrap().to_owned())
                                                .collect(),
                                        }
                                    })
                                    .collect::<Vec<_>>();
                                compare(i, &oracle, &converted, &a, at, &label);
                                units += 4;
                            }
                            println!("Q1 view={view:?} epoch={} staff={staff} at={at:?} templates=8 entries=4 mismatch=0",epoch.0);
                        }
                    }
                }
                assert_eq!(units, 1536);
                println!("Q1 view={view:?} checked={units} mismatch=0");
            }
        });
}

#[test]
fn q1_request_quotas_and_hidden_zero_hop_anchor() {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async{
        let dir=tempfile::tempdir().unwrap();
        let db=Embedded::open(dir.path(),TENANT,"main").await.unwrap();
        let (_nodes,heads)=setup(&db).await;
        let ctx=db.context("reader","default",Some(heads[0]),Some(TimestampNs(2))).await.unwrap();
        let query=&forms()[5].sparql;
        let view=GovernanceView::AuthorizedDomain;
        let base=ReasoningBudget{max_candidates:100_000,max_bytes:4<<20,max_derived:10_000,max_depth:2,..Default::default()};
        assert!(!sparql_bounded_with_view(&db,ctx.clone(),query,base,view).await.unwrap()["rows"].as_array().unwrap().is_empty());
        for (name,budget) in [
            ("depth",ReasoningBudget{max_depth:1,..base}),
            ("candidates",ReasoningBudget{max_candidates:0,..base}),
            ("outputs",ReasoningBudget{max_derived:0,..base}),
            ("memory",ReasoningBudget{max_bytes:0,..base}),
            ("deadline",ReasoningBudget{timeout:std::time::Duration::ZERO,..base}),
        ] {
            let error=sparql_bounded_with_view(&db,ctx.clone(),query,budget,view).await.unwrap_err();
            assert!(matches!(error, InteropError::Engine(Error::Timeout{..}|Error::ReasoningBudget{..})) ||
                matches!(&error,InteropError::Sparql(d) if d.code=="BudgetExceeded"),"{name}: {error}");
            assert!(!sparql_bounded_with_view(&db,ctx.clone(),query,base,view).await.unwrap()["rows"].as_array().unwrap().is_empty());
            println!("Q1 quota={name} denied_then_control_ok=true diagnostic={error}");
        }
        let reviewer=db.context("operator","private",None,None).await.unwrap();
        let seed=format!("<urn:q1:secret> <{}> \"5\"^^<http://www.w3.org/2001/XMLSchema#integer> .",iri("mark"));
        let commit=import_rdf(&db,&reviewer,Format::NTriples,seed.as_bytes(),None,"secret-marker",&CallCancel::default()).await.unwrap().commit;
        let high=db.context("operator","private",Some(commit),Some(TimestampNs(2))).await.unwrap();
        let low=db.context("reader","default",Some(commit),Some(TimestampNs(2))).await.unwrap();
        let rows=raw_scan(&db.session_with_view(high.clone(),view).await.unwrap(),MARK).await;
        assert_eq!(rows.len(),1);
        let params=BTreeMap::from([("anchor".into(),json!(rows[0].s))]);
        let form=&forms()[6];
        for (caller,expected) in [(low,0),(high,1)]{
            let stmt=form.sparql.replace("urn:q1:n1","urn:q1:secret");
            assert_eq!(sparql_with_view(&db,caller.clone(),&stmt,view).await.unwrap()["rows"].as_array().unwrap().len(),expected);
            let pgq="SELECT * FROM GRAPH_TABLE(g MATCH (a)-[:knows*0..0]->(b) WHERE a=$anchor COLUMNS(b))";
            let gql="MATCH (a)-[:knows*0..0]->(b) WHERE a=$anchor RETURN b";
            for (dialect,stmt) in [(Dialect::Pgq,pgq),(Dialect::Gql,gql)]{
                assert_eq!(db.query_with_view(caller.clone(),dialect,stmt,&params,view).await.unwrap().rows.len(),expected);
            }
        }
    });
}
