use super::*;
use crate::rdf::{Triple, XSD};
use ontobase_traits::{TimestampNs, TrustTier, ValidInterval};
use serde_json::Value;

fn iri(s: &str) -> Term {
    Term::Iri(format!("urn:{s}"))
}
fn edge(id: &str, s: &str, p: &str, o: &str, a: i64, b: i64) -> Visible {
    Visible {
        triple: Triple {
            subject: iri(s),
            predicate: format!("urn:{p}"),
            object: iri(o),
        },
        interval: ValidInterval::new(TimestampNs(a), Some(TimestampNs(b))).unwrap(),
        trust: TrustTier::UserDirect,
        witnesses: vec![super::super::Witness {
            fact_id: id.into(),
            kind: "stated",
        }],
    }
}
fn query(q: &str, graph: &[Visible], t: Option<i64>) -> Value {
    evaluate(
        &parse(q).unwrap(),
        graph,
        t.map(TimestampNs),
        Default::default(),
    )
    .unwrap()
}
fn active(v: &Value, at: i64) -> Vec<&Value> {
    v["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| {
            r["valid_start_ns"]
                .as_str()
                .unwrap()
                .parse::<i64>()
                .unwrap()
                <= at
                && r["valid_end_ns"]
                    .as_str()
                    .is_none_or(|n| at < n.parse::<i64>().unwrap())
        })
        .collect()
}
#[test]
fn optional_complements_multisets_and_distinct_cover_each_integer_instant() {
    let graph = [
        edge("0", "x", "left", "base", 0, 10),
        edge("1", "x", "right", "y", 2, 5),
        edge("2", "x", "right", "z", 7, 8),
        edge("3", "x", "right", "other", 4, 5),
        edge("4", "x", "right", "y", 4, 5),
    ];
    let q = "SELECT ?x WHERE { ?x <urn:left> <urn:base> . OPTIONAL { ?x <urn:right> ?y } }";
    let bound = "SELECT ?y WHERE { ?x <urn:left> <urn:base> . OPTIONAL { ?x <urn:right> ?y } }";
    let full = query(q, &graph, None);
    let bindings = query(bound, &graph, None);
    let unique = query(&q.replace("SELECT", "SELECT DISTINCT"), &graph, None);
    for t in -1..=10 {
        let count = if !(0..10).contains(&t) {
            0
        } else if t == 4 {
            2
        } else {
            1
        };
        assert_eq!(active(&full, t).len(), count);
        assert_eq!(active(&unique, t).len(), usize::from(count > 0));
        let history = active(&bindings, t);
        assert!(
            history
                .iter()
                .all(|r| r["bindings"].get("y").is_some() == ((2..5).contains(&t) || t == 7))
        );
        assert_eq!(active(&query(q, &graph, Some(t)), t).len(), count);
    }
    let f = query(
        "SELECT ?y WHERE { ?x <urn:left> <urn:base> OPTIONAL { ?x <urn:right> ?y FILTER (?y = <urn:absent>) } }",
        &graph,
        None,
    );
    assert_eq!(f["rows"].as_array().unwrap().len(), 1);
    assert_eq!(f["rows"][0]["valid_end_ns"], "10");
}
#[test]
fn construct_checks_actual_triple_and_inherits_where_taint() {
    let mut choose = edge("1", "s", "where", "o", 0, 10);
    choose.trust = TrustTier::ExternalUntrusted;
    let graph = [choose, edge("2", "s", "confirmed", "o", 2, 8)];
    let q = "CONSTRUCT { ?s <urn:confirmed> ?o . ?s <urn:missing> ?o . ?absent <urn:confirmed> ?o } WHERE { ?s <urn:where> ?o }";
    let v = query(q, &graph, None);
    assert_eq!(v["rows"].as_array().unwrap().len(), 1);
    let row = &v["rows"][0];
    assert_eq!(row["trust"], "external_untrusted");
    assert_eq!(row["valid_start_ns"], "2");
    assert_eq!(row["valid_end_ns"], "8");
    assert_eq!(row["witnesses"].as_array().unwrap().len(), 2);
}
#[test]
fn prefix_ask_order_filters_and_paths_observe_authorized_time_slices() {
    let graph = [
        edge("1", "a", "p", "b", 0, 10),
        edge("2", "b", "p", "c", 2, 7),
        edge("3", "a", "p", "a", 5, 9),
    ];
    assert_eq!(
        query(
            "BASE <http://example/> PREFIX v: <urn:> ASK { v:a v:p/v:p v:c }",
            &graph,
            Some(2)
        )["value"],
        true
    );
    assert_eq!(
        query("ASK { <urn:c> ^<urn:p>{2,2} <urn:a> }", &graph, Some(7))["value"],
        false
    );
    assert_eq!(
        query("ASK { <urn:no> <urn:p>{0,0} <urn:no> }", &graph, None)["value"],
        false
    );
    assert_eq!(
        query("ASK { <urn:c> ^<urn:p> <urn:b> }", &graph, Some(2))["value"],
        true
    );
    let q = "SELECT ?s ?o WHERE { { ?s <urn:p> ?o } UNION { ?s <urn:p> ?o } FILTER (BOUND(?s) && ISIRI(?o) && REGEX(STR(?o), '^urn:[abc]$')) } ORDER BY DESC(?s) ?o LIMIT 1 OFFSET 1";
    assert_eq!(
        query(q, &graph, Some(2))["rows"][0]["bindings"]["s"]["iri"],
        "urn:b"
    );
    let mut d = edge("d", "x", "n", "v", 0, 1);
    d.triple.object = Term::Literal {
        lexical: "01".into(),
        datatype: format!("{XSD}integer"),
    };
    assert_eq!(
        query(
            "ASK { ?s <urn:n> ?v FILTER (ISNUMERIC(?v) && ISLITERAL(?v) && ?v = 1 && !BOUND(?missing)) }",
            &[d],
            None
        )["value"],
        true
    );
}
#[test]
fn regex_requires_the_exact_xsd_string_datatype() {
    let graph = [edge("test", "s", "p", "value", 0, 1)];
    let source =
        |pattern: &str| format!("ASK {{ <urn:s> <urn:p> ?v FILTER (REGEX(STR(?v),{pattern})) }}");
    for pattern in [
        "'value'",
        "'value'^^<http://www.w3.org/2001/XMLSchema#string>",
    ] {
        assert_eq!(query(&source(pattern), &graph, Some(0))["value"], true);
    }
    for datatype in [
        "urn:other#string",
        "https://www.w3.org/2001/XMLSchema#string",
        "http://www.w3.org/2001/XMLSchema#integer",
    ] {
        let q = source(&format!("'1'^^<{datatype}>"));
        assert!(parse(&q).is_err(), "{datatype}");
    }
}

#[test]
fn unsupported_features_report_original_utf8_columns_and_spans() {
    for op in ["INSERT", "DELETE", "LOAD", "CLEAR", "SERVICE"] {
        let text = format!("# 中文\r\n  {op} {{}}");
        let d = parse(&text).unwrap_err();
        assert_eq!(d.code, "UnsupportedFeature", "{text}");
        assert_eq!(&text[d.start..d.end], op);
        assert_eq!((d.line, d.column), (2, 3));
    }
    for path in ["*", "+", "{1,}", "{?m,2}", "{0,9}"] {
        let text = format!("ASK {{ <urn:中> <urn:p>{path} ?s }}");
        assert_eq!(
            parse(&text).unwrap_err().code,
            "UnsupportedFeature",
            "{text}"
        );
    }
    for text in [
        "ASK { { SELECT ?s WHERE { ?s <urn:p> ?o } } }",
        "SELECT (COUNT(?s) AS ?n) WHERE { ?s <urn:p> ?o }",
        "ASK { ?s <urn:p> ?o FILTER (REGEX(STR(?o),'(?=x)')) }",
    ] {
        assert_eq!(
            parse(text).unwrap_err().code,
            "UnsupportedFeature",
            "{text}"
        );
    }
    assert!(parse("ASK { <urn:s> <urn:p>{5,2} ?o }").is_err());
}

#[test]
fn historical_ask_coalesces_truth_but_keeps_separate_evidence() {
    let graph = [
        edge("p", "s", "p", "one", 0, 3),
        edge("q", "s", "p", "two", 3, 5),
        edge("r", "s", "p", "three", 7, 9),
    ];
    let v = query("ASK { <urn:s> <urn:p> ?x }", &graph, None);
    assert_eq!(
        v["intervals"],
        serde_json::json!([
        {"valid_start_ns":"0","valid_end_ns":"5"},
        {"valid_start_ns":"7","valid_end_ns":"9"}])
    );
    assert_eq!(v["evidence"].as_array().unwrap().len(), 3);
}

#[test]
fn historical_limit_applies_when_the_winner_and_numeric_type_change() {
    let score = |s: &str, kind: &str, value: &str, start, end| {
        let mut fact = edge(s, s, "score", "x", start, end);
        fact.triple.object = Term::Literal {
            lexical: value.into(),
            datatype: format!("{XSD}{kind}"),
        };
        fact
    };
    let graph = [
        score("a", "integer", "9007199254740993", 0, 5),
        score("a", "integer", "9007199254740991", 5, 10),
        score("b", "double", "9007199254740992", 0, 10),
        score("c", "double", "NaN", 0, 10),
    ];
    let q = "SELECT ?s WHERE { ?s <urn:score> ?v } ORDER BY ?v LIMIT 1";
    let out = query(q, &graph, None);
    for t in 0..10 {
        let history = active(&out, t);
        assert_eq!(history.len(), 1);
        assert_eq!(
            history[0]["bindings"]["s"]["iri"],
            if t < 5 { "urn:b" } else { "urn:a" }
        );
        assert_eq!(
            active(&query(q, &graph, Some(t)), t)[0]["bindings"],
            history[0]["bindings"]
        );
    }
}

#[test]
fn budget_and_timeout_fail_before_returning_an_answer() {
    let graph = [
        edge("p", "s", "p", "one", 0, 3),
        edge("q", "s", "p", "two", 0, 3),
    ];
    let q = parse("SELECT ?s ?o WHERE { ?s <urn:p> ?o }").unwrap();
    let run = |opts| evaluate(&q, &graph, Some(TimestampNs(1)), opts);
    let opts = ontobase_query::join::JoinOptions::default();
    assert_eq!(
        run(ontobase_query::join::JoinOptions {
            max_probes: 0,
            ..opts
        })
        .unwrap_err()
        .code,
        "BudgetExceeded"
    );
    assert_eq!(
        run(ontobase_query::join::JoinOptions {
            max_rows: 1,
            ..opts
        })
        .unwrap_err()
        .code,
        "BudgetExceeded"
    );
    assert_eq!(
        run(ontobase_query::join::JoinOptions {
            max_rows: 2,
            ..opts
        })
        .unwrap()["rows"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for work in [true, false] {
        let with_limit = |n| {
            if work {
                run(ontobase_query::join::JoinOptions {
                    max_visits: n,
                    ..opts
                })
            } else {
                run(ontobase_query::join::JoinOptions {
                    max_bytes: n,
                    ..opts
                })
            }
        };
        let (mut low, mut high) = (
            0,
            if work {
                opts.max_visits
            } else {
                opts.max_bytes
            },
        );
        while high - low > 1 {
            let middle = low + (high - low) / 2;
            if with_limit(middle).is_ok() {
                high = middle
            } else {
                low = middle
            }
        }
        assert_eq!(
            with_limit(high).unwrap()["rows"].as_array().unwrap().len(),
            2
        );
        assert_eq!(with_limit(low).unwrap_err().code, "BudgetExceeded");
    }
    assert_eq!(
        run(ontobase_query::join::JoinOptions {
            timeout: std::time::Duration::ZERO,
            ..opts
        })
        .unwrap_err()
        .code,
        "Timeout"
    );
}
