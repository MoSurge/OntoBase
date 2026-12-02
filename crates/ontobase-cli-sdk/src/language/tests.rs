use super::*;
use ontobase_metamodel::{Datatype, Property};
use serde_json::json;

fn bind(dialect: Dialect, source: &str, params: &[(&str, Value)]) -> Result<bind::Plan> {
    let statement = parser::parse(dialect, source)?;
    let mut model = OntologyDefinition::new(1, 1);
    for (id, name, datatype) in [
        (2, "knows", Datatype::Node),
        (3, "price", Datatype::Decimal128 { scale: 2 }),
        (4, "tag", Datatype::Utf8),
        (5, "active", Datatype::Bool),
    ] {
        model.tbox.predicates.insert(
            id,
            Property {
                name: name.into(),
                datatype,
                domain: None,
                range: None,
            },
        );
    }
    model.rbox.functional.extend([3, 5]);
    let params = params
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    bind::compile(dialect, &statement, &model, &params)
}
#[test]
fn rejects_unsupported_grammar_at_original_byte_offsets() {
    for (dialect, query, token) in [
        (
            Dialect::Pgq,
            "SELECT COUNT(*) FROM GRAPH_TABLE(g MATCH (a) COLUMNS(a))",
            "COUNT",
        ),
        (
            Dialect::Gql,
            "OPTIONAL MATCH (a)-[:knows]->(b) RETURN a",
            "OPTIONAL",
        ),
        (Dialect::Gql, "MATCH (a)-[:knows*]->(b) RETURN a", "*"),
        (
            Dialect::Gql,
            "MATCH (a)-[:knows]->(b) RETURN a UNION MATCH (c) RETURN c",
            "UNION",
        ),
        (
            Dialect::Gql,
            "MATCH (a)-[:knows]->(b) WHERE a=$x OR b=$y RETURN b",
            "OR",
        ),
    ] {
        let err = parser::parse(dialect, query).err().unwrap();
        assert_eq!(err.code(), "UnsupportedFeature");
        let span = err.span.unwrap();
        assert_eq!(&query[span.start..span.end], token);
        assert_eq!(
            serde_json::to_value(err).unwrap()["dialect"],
            json!(dialect)
        );
    }
    assert_eq!(
        parser::parse(Dialect::Gql, "MATCH (a)-[:knows]->(b RETURN b")
            .err()
            .unwrap()
            .code(),
        "SyntaxError"
    );
    assert_eq!(
        parser::parse(Dialect::Gql, &"(".repeat(200))
            .err()
            .unwrap()
            .code(),
        "BudgetExceeded"
    );
    assert_eq!(
        parser::parse(Dialect::Gql, &"x ".repeat(5000))
            .err()
            .unwrap()
            .code(),
        "BudgetExceeded"
    );
}
#[test]
fn typed_parameters_keep_exact_decimals_and_reject_binding_and_cardinality_errors() {
    let q =
        "MATCH (a)-[:knows]->(b) WHERE b.price = $p AND b.active = $flag RETURN b.price AS price";
    assert!(
        bind(
            Dialect::Gql,
            q,
            &[("p", json!("1.2300")), ("flag", json!(true))]
        )
        .is_ok()
    );
    for (params, code) in [
        (
            vec![("p", json!("1.231")), ("flag", json!(true))],
            "TypeError",
        ),
        (vec![("p", json!("1.23")), ("flag", json!(1))], "TypeError"),
        (vec![("p", json!("1.23"))], "BindingError"),
    ] {
        assert_eq!(bind(Dialect::Gql, q, &params).err().unwrap().code(), code);
    }
    for (query, code) in [
        ("MATCH (a)-[:knows]->(b) RETURN missing", "BindingError"),
        ("MATCH (a)-[:knows]->(b) RETURN b.tag", "TypeError"),
        ("MATCH (a)-[:knows]->(b) RETURN b.unknown", "BindingError"),
        (
            "MATCH (a)-[edge:knows]->(b) RETURN edge.price",
            "UnsupportedFeature",
        ),
        (
            "MATCH (a)-[:knows]->(b) RETURN b ORDER BY missing",
            "BindingError",
        ),
        ("MATCH (a) RETURN a", "UnsupportedFeature"),
    ] {
        assert_eq!(bind(Dialect::Gql, query, &[]).err().unwrap().code(), code);
    }
    let long = format!("MATCH {} RETURN a", vec!["(a)-[:knows]->(b)"; 65].join(","));
    assert!(
        bind(
            Dialect::Gql,
            "MATCH (公司)-[:knows]->(客户) RETURN 客户 AS 名称",
            &[]
        )
        .is_ok()
    );
    assert_eq!(
        bind(Dialect::Gql, &long, &[]).err().unwrap().code(),
        "BudgetExceeded"
    );
}
