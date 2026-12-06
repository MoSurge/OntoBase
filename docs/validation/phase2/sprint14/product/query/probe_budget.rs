#[test]
fn exact_probe_quota_on_two_consecutive_edges() {
    let graph = [edge("left", "a", "p", "b", 0, 10), edge("right", "b", "q", "c", 0, 10)];
    let paths = [
        "SELECT ?o WHERE { <urn:a> <urn:p> ?m . ?m <urn:q> ?o }",
        "SELECT ?o WHERE { ?m <urn:q> ?o . <urn:a> <urn:p> ?m }",
    ];
    for sql in paths {
        let query = parse(sql).unwrap();
        for cap in [2, 1, 3, 2] {
            let options = ontobase_query::join::JoinOptions {
                max_probes: cap, ..Default::default()
            };
            let result = evaluate(&query, &graph, Some(TimestampNs(3)), options);
            if cap == 1 {
                let error = result.unwrap_err();
                assert_eq!((error.code, error.feature.as_str()), ("BudgetExceeded", "graph probes"));
                println!("probe-limit=1 error=BudgetExceeded resource=graph_probes");
            } else {
                let value = result.unwrap();
                let rows = value["rows"].as_array().unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0]["bindings"]["o"]["iri"], "urn:c");
                assert_eq!(rows[0]["valid_start_ns"], "3");
                assert_eq!(rows[0]["valid_end_ns"], "4");
                assert_eq!(rows[0]["witnesses"], serde_json::json!([
                    {"fact_id":"left", "kind":"stated"}, {"fact_id":"right", "kind":"stated"}
                ]));
                println!("probe-limit={cap} rows=1 witnesses=left,right interval=[3,4)");
            }
        }
    }
}
