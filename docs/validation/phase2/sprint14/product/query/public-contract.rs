use ontobase_cli_sdk::{
    Embedded,
    interop::{InteropError, sparql_with_view},
};
use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_traits::*;
use serde_json::Value;
use std::{collections::BTreeSet, io::ErrorKind, net::TcpListener};

const TENANT: TenantId = TenantId(34);
fn fact(id: u64, p: u32, val: i64, a: i64, b: i64, secret: bool) -> FactChange {
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(TENANT.0, id).unwrap(),
                tenant: TENANT,
                namespace: "test".into(),
                kind: FactKind::Stated,
                trust: TrustTier::UserDirect,
                policy_tags: if secret {
                    BTreeSet::from(["staff".into()])
                } else {
                    BTreeSet::new()
                }
                .into(),
            },
            subject: NodeId::Entity(EntityId::new(TENANT.0, 1).unwrap()),
            predicate: PredId::new(p),
            object: EncodedValue::int64(val),
            valid: ValidInterval::new(TimestampNs(a), Some(TimestampNs(b))).unwrap(),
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
const SELECT: &str = "SELECT ?v WHERE { ?s <urn:left> ?base OPTIONAL { ?s <urn:right> ?v } }";
fn rows(v: &Value) -> &[Value] {
    v["rows"].as_array().unwrap()
}
fn at(v: &Value, t: i64) -> Vec<&Value> {
    rows(v)
        .iter()
        .filter(|r| {
            r["valid_start_ns"]
                .as_str()
                .unwrap()
                .parse::<i64>()
                .unwrap()
                <= t
                && r["valid_end_ns"]
                    .as_str()
                    .is_none_or(|x| t < x.parse::<i64>().unwrap())
        })
        .collect()
}
fn value(row: &Value) -> Option<i64> {
    row["bindings"]["v"]["literal"]["lexical"]
        .as_str()
        .map(|s| s.parse().unwrap())
}
fn spans(v: &Value, unbound_only: bool) -> Vec<(i64, i64)> {
    let mut s: Vec<_> = rows(v)
        .iter()
        .filter(|r| !unbound_only || value(r).is_none())
        .map(|r| {
            (
                r["valid_start_ns"].as_str().unwrap().parse().unwrap(),
                r["valid_end_ns"].as_str().unwrap().parse().unwrap(),
            )
        })
        .collect();
    s.sort();
    s
}
async fn queries(db: &Embedded, ctx: &AuthContext, text: &str) -> Value {
    sparql_with_view(db, ctx.clone(), text, GovernanceView::AuthorizedDomain)
        .await
        .unwrap()
}
async fn q3(db: &Embedded) {
    let hidden_only = write(
        db,
        vec![
            fact(1, 2, 1, 0, 10, false),
            fact(2, 3, 14, 4, 7, true),
            fact(7, 3, 11, 2, 5, true),
            fact(8, 3, 12, 7, 8, true),
        ],
    )
    .await;
    let published = write(
        db,
        vec![
            fact(3, 3, 11, 2, 5, false),
            fact(4, 3, 12, 7, 8, false),
            fact(5, 3, 13, 4, 5, false),
            // Same value and same subject again, with an additional independent proof slice.
            fact(6, 3, 11, 4, 5, false),
        ],
    )
    .await;
    for (epoch, present) in [(hidden_only, false), (published, true)] {
        let low = db
            .context("reader", "test", Some(epoch), None)
            .await
            .unwrap();
        let mut high = low.clone();
        high.policy_tags.insert("staff".into());
        let low_rows = queries(db, &low, SELECT).await;
        let high_rows = queries(db, &high, SELECT).await;
        let bag = queries(db, &low, &SELECT.replace("SELECT ?v", "SELECT ?base")).await;
        let unique = queries(
            db,
            &low,
            &SELECT.replace("SELECT ?v", "SELECT DISTINCT ?base"),
        )
        .await;
        let reject_right = queries(
            db,
            &low,
            &SELECT.replace("?v } }", "?v FILTER (?v = 99) } }"),
        )
        .await;
        let expected_unbound = if present {
            vec![(0, 2), (5, 7), (8, 10)]
        } else {
            vec![(0, 10)]
        };
        assert_eq!(spans(&low_rows, true), expected_unbound);
        assert_eq!(spans(&reject_right, true), [(0, 10)]);
        for t in -1..=10 {
            let mut expected = vec![];
            if present && (2..5).contains(&t) {
                expected.push(Some(11));
            }
            if present && t == 4 {
                expected.push(Some(13));
            }
            if present && t == 7 {
                expected.push(Some(12));
            }
            let mut privileged = expected.clone();
            if !present && (2..5).contains(&t) {
                privileged.push(Some(11));
            }
            if !present && t == 7 {
                privileged.push(Some(12));
            }
            if (4..7).contains(&t) {
                privileged.push(Some(14));
            }
            for list in [&mut expected, &mut privileged] {
                if list.is_empty() && (0..10).contains(&t) {
                    list.push(None);
                }
            }
            for (output, expected_values) in [(&low_rows, &expected), (&high_rows, &privileged)] {
                let mut found: Vec<_> = at(output, t).into_iter().map(value).collect();
                found.sort();
                assert_eq!(&found, expected_values, "E={epoch:?} t={t}");
            }
            assert_eq!(at(&bag, t).len(), expected.len());
            assert_eq!(at(&unique, t).len(), usize::from((0..10).contains(&t)));
        }
        if present {
            let bound = at(&low_rows, 4)
                .into_iter()
                .find(|r| value(r) == Some(11))
                .unwrap();
            let ids: BTreeSet<_> = bound["witnesses"]
                .as_array()
                .unwrap()
                .iter()
                .map(|w| u64::from_str_radix(w["fact_id"].as_str().unwrap(), 16).unwrap())
                .collect();
            let expected = BTreeSet::from(
                [1, 3, 6]
                    .map(|n| u64::from_be_bytes(FactId::new(TENANT.0, n).unwrap().to_be_bytes())),
            );
            assert_eq!(ids, expected);
        }
        println!(
            "Q3 E={} public_rights={present} public_unbound={expected_unbound:?} tick_checks=12 low/high=2 bag/distinct=2 hidden_right_positive=[4,7) checks=ok",
            epoch.0
        );
    }
}
fn journals(dir: &std::path::Path) -> BTreeSet<(std::ffi::OsString, u64, [u8; 32])> {
    let journals: BTreeSet<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.path().extension().is_some_and(|suffix| suffix == "jnl"))
        .map(|e| {
            let mut digest = blake3::Hasher::new();
            let size =
                std::io::copy(&mut std::fs::File::open(e.path()).unwrap(), &mut digest).unwrap();
            (e.file_name(), size, *digest.finalize().as_bytes())
        })
        .collect();
    assert!(!journals.is_empty());
    journals
}
async fn q4(db: &Embedded, dir: &std::path::Path) {
    let ctx = db.context("reader", "test", None, None).await.unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/probe", listener.local_addr().unwrap());
    let host = db.host();
    let manifest = host
        .catalog()
        .read_manifest(db.branch(), None)
        .await
        .unwrap();
    let watermark = host
        .storage()
        .entailed_checkpoint(db.branch(), None)
        .await
        .unwrap();
    let wals = journals(dir);
    // The markers delimit the expected offending source token and are never sent to the parser.
    let cases = [
        (
            "ASK { <urn:中> <urn:p>«*» ?o }",
            "property path",
            "UnsupportedFeature",
        ),
        (
            "ASK { <urn:中> <urn:p>«+» ?o }",
            "property path",
            "UnsupportedFeature",
        ),
        (
            "ASK { <urn:中> <urn:p>{1,«}» ?o }",
            "variable or unbounded path",
            "UnsupportedFeature",
        ),
        (
            "ASK { <urn:中> <urn:p>{1,«?n»} ?o }",
            "variable or unbounded path",
            "UnsupportedFeature",
        ),
        (
            "ASK { <urn:中> <urn:p>{0,«9»} ?o }",
            "path bound exceeds eight",
            "UnsupportedFeature",
        ),
        (
            "ASK { <urn:中> <urn:p>{5,2«}» ?o }",
            "descending path bounds",
            "SyntaxError",
        ),
        (
            "ASK { «SERVICE» <ENDPOINT> { ?s ?p ?o } }",
            "SERVICE",
            "UnsupportedFeature",
        ),
        (
            "«INSERT» DATA { <urn:a> <urn:p> <urn:b> }",
            "INSERT",
            "UnsupportedFeature",
        ),
        (
            "«DELETE» DATA { <urn:a> <urn:p> <urn:b> }",
            "DELETE",
            "UnsupportedFeature",
        ),
        ("«LOAD» <ENDPOINT>", "LOAD", "UnsupportedFeature"),
        ("«CLEAR» ALL", "CLEAR", "UnsupportedFeature"),
        (
            "ASK { { «SELECT» ?s WHERE { ?s <urn:p> ?o } } }",
            "SELECT",
            "UnsupportedFeature",
        ),
        (
            "SELECT («COUNT»(?s) AS ?n) WHERE { ?s <urn:p> ?o }",
            "COUNT",
            "UnsupportedFeature",
        ),
        (
            "ASK { ?s <urn:p> ?o FILTER (REGEX(STR(?o),«'(?=x)'»)) }",
            "REGEX pattern",
            "UnsupportedFeature",
        ),
    ];
    for (marked, feature, code) in cases {
        let marked = format!("# 中文\r\n  {}", marked.replace("ENDPOINT", &endpoint));
        let (before, rest) = marked.split_once('«').unwrap();
        let (token, after) = rest.split_once('»').unwrap();
        let q = format!("{before}{token}{after}");
        let err = sparql_with_view(db, ctx.clone(), &q, GovernanceView::AuthorizedDomain)
            .await
            .unwrap_err();
        let InteropError::Sparql(diag) = err else {
            panic!("unexpected rejection {err:?}")
        };
        let column = before.rsplit_once("\r\n").unwrap().1.chars().count() + 1;
        assert_eq!(
            (diag.dialect, diag.code, &*diag.feature),
            ("sparql", code, feature),
            "{q}"
        );
        assert_eq!(
            (diag.start, diag.end, diag.line, diag.column),
            (before.len(), before.len() + token.len(), 2, column),
            "{q}"
        );
        assert_eq!(&q[diag.start..diag.end], token);
        assert_eq!(
            host.catalog()
                .read_manifest(db.branch(), None)
                .await
                .unwrap()
                .commit,
            manifest.commit
        );
        assert_eq!(
            host.storage()
                .entailed_checkpoint(db.branch(), None)
                .await
                .unwrap(),
            watermark
        );
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        assert_eq!(journals(dir), wals);
        println!(
            "Q4 token={token:?} dialect={} code={} feature={feature:?} bytes={}..{} line={} column={} source_commits=0 checkpoint_changes=0 changed_WAL_bytes=0 service_connections=0",
            diag.dialect, diag.code, diag.start, diag.end, diag.line, diag.column
        );
    }
}
fn main() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let temp = tempfile::tempdir().unwrap();
            let db = Embedded::open(temp.path(), TENANT, "main").await.unwrap();
            let mut schema = OntologyDefinition::new(1, 1);
            for (id, p) in [(2, "urn:left"), (3, "urn:right")] {
                schema.tbox.predicates.insert(
                    id,
                    Property {
                        name: p.into(),
                        datatype: Datatype::Int64,
                        domain: None,
                        range: None,
                    },
                );
            }
            db.define_schema(&schema, SchemaEpoch(0)).await.unwrap();
            q3(&db).await;
            q4(&db, temp.path()).await;
        });
}
