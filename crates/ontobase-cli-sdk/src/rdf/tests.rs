use super::*;
use ontobase_id::{DecimalScale, TimestampNs};

#[test]
fn rejects_fixed_malformed_corpus_with_locations() {
    for fmt in [Format::NTriples, Format::Turtle, Format::JsonLd] {
        let value = |x: &str, n: &str| {
            if fmt == Format::JsonLd {
                serde_json::json!({"@id":"urn:s","urn:p":{"@type":format!("{XSD}{n}"),"@value":x}})
                    .to_string()
            } else {
                format!("<urn:s> <urn:p> \"{x}\"^^<{XSD}{n}> .")
            }
        };
        let json = fmt == Format::JsonLd;
        let cases = [
            (
                "truncated",
                if json { "{\"".into() } else { "<urn:s>".into() },
            ),
            (
                "bad escape",
                if json {
                    r#"{"@id":"urn:s","urn:p":"\uD800"}"#.into()
                } else {
                    r#"<urn:s> <urn:p> "\uD800" ."#.into()
                },
            ),
            ("datatype", value("a", "unregistered")),
            ("integer overflow", value("9223372036854775808", "integer")),
            (
                "decimal scale",
                value("0.000000000000000000000000000000000000001", "decimal"),
            ),
            ("date", value("1970-02-30T00:00:00Z", "dateTime")),
            ("document size", " ".repeat(MAX_DOCUMENT + 1)),
            ("literal size", value(&"z".repeat(MAX_TERM + 1), "string")),
        ];
        for (name, source) in cases {
            let error = parse(fmt, source.as_bytes(), None).unwrap_err();
            assert!(
                error.span.line > 0 && error.span.column > 0 && error.span.end <= source.len(),
                "{name}"
            );
            println!(
                "{fmt:?}/{name} {} at {}..{} {}:{}",
                error.code, error.span.start, error.span.end, error.span.line, error.span.column
            );
        }
    }
    for source in [
        r#"{"@context":"file:///offline","@id":"urn:a"}"#.into(),
        r#"{"x":1,"\u0078":2}"#.into(),
        "[".repeat(80) + &"]".repeat(80),
        r#"{"@reverse":{"urn:p":{"@id":"urn:x"}}}"#.into(),
    ] {
        assert!(parse(Format::JsonLd, source.as_bytes(), None).is_err());
    }
    assert!(parse(Format::Turtle, b"bad:x <urn:p> <urn:o> .", None).is_err());
    assert!(parse(Format::JsonLd, br#"{"@id":"urn:s","unknown":"x"}"#, None).is_err());
}

fn triples(format: Format, s: &str) -> Vec<Triple> {
    parse(format, s.as_bytes(), None)
        .unwrap()
        .into_iter()
        .map(|r| r.triple)
        .collect()
}
fn literal(s: &str, ty: &str) -> Term {
    Term::Literal {
        lexical: s.into(),
        datatype: format!("{XSD}{ty}"),
    }
}
fn canonical(g: &[Triple], f: Format) -> Vec<u8> {
    serialize(f, g).unwrap()
}

#[test]
fn numeric_values_and_rdf_terms_have_independent_equality() {
    let g = triples(
        Format::Turtle,
        r#"@prefix ex: <urn:example:> . ex:a ex:p 01, +1, 1, -0, .5, 1.e2 ."#,
    );
    assert_eq!(g.len(), 6);
    assert_eq!(g[0].object, literal("01", "integer"));
    assert_ne!(g[0].object, g[2].object);
    for word in ["01", "+1", "1"] {
        assert_eq!(
            literal_value(word, &format!("{XSD}integer"), None),
            Ok(LiteralValue::Integer(1))
        );
    }
    for s in ["-9223372036854775808", "9223372036854775807"] {
        assert!(matches!(
            literal_value(s, &format!("{XSD}integer"), None),
            Ok(LiteralValue::Integer(_))
        ));
    }
    for s in ["9223372036854775808", "--1", "+", "1.0"] {
        assert!(literal_value(s, &format!("{XSD}integer"), None).is_err());
    }
    for s in ["-0.0", "5E-324", "INF", "+INF", "-INF", "NaN"] {
        assert!(literal_value(s, &format!("{XSD}double"), None).is_ok());
    }
    for s in ["nan", "infinity", "1e-1000", "9e1000", "-NaN", "+"] {
        assert!(literal_value(s, &format!("{XSD}double"), None).is_err());
    }
    let dt = format!("{XSD}decimal");
    assert_eq!(
        literal_value("00012.3400", &dt, Some(DecimalScale::new(2).unwrap())).unwrap(),
        LiteralValue::Decimal(
            ontobase_id::Decimal128::new(1234, DecimalScale::new(2).unwrap()).unwrap()
        )
    );
    assert!(literal_value("1.01", &dt, Some(DecimalScale::new(1).unwrap())).is_err());
    assert!(literal_value(&"9".repeat(38), &dt, Some(DecimalScale::new(0).unwrap())).is_ok());
    assert!(literal_value("1", &dt, Some(DecimalScale::new(38).unwrap())).is_err());
    let valid = format!(
        "<urn:s> <urn:ontobase:rdf:v1:sourceCommit> \"{}\"^^<{XSD}integer> .",
        u64::MAX
    );
    assert!(parse(Format::NTriples, valid.as_bytes(), None).is_ok());
    assert!(
        parse(
            Format::NTriples,
            valid.replace("v1:sourceCommit", "v1:other").as_bytes(),
            None
        )
        .is_err()
    );
}

#[test]
fn date_time_is_exact_and_checked_over_entire_i64_domain() {
    for n in [i64::MIN, -1_000_000_001, -1, 0, 1, 1_000_000_001, i64::MAX] {
        assert_eq!(
            timestamp(&timestamp_lexical(TimestampNs(n))),
            Ok(TimestampNs(n))
        );
    }
    assert_eq!(timestamp("1970-01-01T14:00:00+14:00"), Ok(TimestampNs(0)));
    assert_eq!(
        timestamp("1969-12-31T23:59:59.999999999Z"),
        Ok(TimestampNs(-1))
    );
    assert!(timestamp("2000-02-29T00:00:00Z").is_ok());
    for s in [
        "1900-02-29T00:00:00Z",
        "2000-04-31T01:00:00Z",
        "2001-01-01T24:00:00Z",
        "1970-01-01T00:00:00",
        "1970-01-01T00:00:00.0000000000Z",
        "1970-01-01T00:00:60Z",
        "1970-01-01T00:00:00+14:01",
        "1677-09-21T00:12:43.145224191Z",
        "2262-04-11T23:47:16.854775808Z",
    ] {
        assert!(timestamp(s).is_err(), "{s}");
    }
}

#[test]
fn resolve_base_preserves_term_spelling_and_reference_components() {
    let b = Some("http://a/b/c/d;p?q");
    for (r, want) in [
        ("g", "http://a/b/c/g"),
        ("../g", "http://a/b/g"),
        ("./", "http://a/b/c/"),
        ("", "http://a/b/c/d;p?q"),
        ("#s", "http://a/b/c/d;p?q#s"),
        ("?y", "http://a/b/c/d;p?y"),
        ("//g", "http://g"),
        ("../../../g", "http://a/g"),
        ("g/../h", "http://a/b/c/h"),
        ("g/.//h", "http://a/b/c/g//h"),
        ("g?y/../x", "http://a/b/c/g?y/../x"),
        ("HTTP://A/a/../b%2F", "HTTP://A/a/../b%2F"),
        ("urn:例:𐀀", "urn:例:𐀀"),
    ] {
        assert_eq!(resolve_iri(r, b).unwrap(), want, "{r}");
    }
    for s in [
        "http://[xyz]/",
        "http://a:x",
        "http://a/a%2",
        "http://a/a##xx",
        "http://a/a b",
        "1x:a",
        "urn:x\u{fdd0}",
    ] {
        assert!(resolve_iri(s, None).is_err(), "{s}");
    }
    assert!(resolve_iri("x", None).is_err());
}

#[test]
fn three_encodings_share_grounded_graph_and_canonical_blank_node_names() {
    let n = triples(
        Format::NTriples,
        "_:a <urn:p> _:b .\r\n_:b <urn:p> \"你好\\n\\\"😀\" .",
    );
    let t = triples(
        Format::Turtle,
        "PReFix ex: <urn:> _:z ex:p _:x . _:x ex:p '''你好\n\"\\U0001F600''' .",
    );
    let j = triples(
        Format::JsonLd,
        r#"{"@graph":[{"@id":"_:bob","ex:p":{"@value":"你好\n\"😀"}},{"ex:p":{"@id":"_:bob"},"@id":"_:alice"}],"@context":{"ex":"urn:"}}"#,
    );
    for f in [Format::NTriples, Format::Turtle, Format::JsonLd] {
        let encoded = canonical(&n, f);
        assert_eq!(canonical(&t, f), encoded);
        assert_eq!(canonical(&j, f), encoded);
        let parsed = parse(f, &encoded, None)
            .unwrap()
            .into_iter()
            .map(|x| x.triple)
            .collect::<Vec<_>>();
        assert_eq!(canonical(&parsed, f), encoded);
    }
    let ring = triples(
        Format::Turtle,
        "_:w <urn:p> _:u. _:u <urn:p> _:v. _:v <urn:p> _:w.",
    );
    let permuted = triples(
        Format::Turtle,
        "_:b <urn:p> _:c. _:a <urn:p> _:b. _:c <urn:p> _:a.",
    );
    assert_eq!(
        canonical(&ring, Format::NTriples),
        canonical(&permuted, Format::NTriples)
    );
}

#[test]
fn no_network_no_partial_parse_and_precise_utf8_offsets() {
    for s in [
        r#"{"@context":"https://invalid.example/context","urn:p":"v"}"#,
        r#"{"@context":{"@import":"file:///x"}}"#,
        r#"{"@id":"urn:s","\u0040id":"urn:t"}"#,
        r#"{"urn:p":{"@value":"v","@language":"en"}}"#,
        r#"{"@id":"urn:n","@graph":[]}"#,
        r#"{"urn:p":"\ud800"}"#,
        r#"{"urn:p":3.14}"#,
        r#"{"urn:p":"x",}"#,
    ] {
        assert!(parse(Format::JsonLd, s.as_bytes(), None).is_err(), "{s}");
    }
    let s = "<urn:s> <urn:p> \"中😀\" .\r\n<urn:x> ! <urn:o> .";
    let e = parse(Format::NTriples, s.as_bytes(), None).unwrap_err();
    assert_eq!(
        (e.span.start, e.span.line, e.span.column),
        (s.find('!').unwrap(), 2, 9)
    );
    let mut bad = "<urn:s> <urn:p> \"中😀".as_bytes().to_vec();
    bad.push(0xff);
    assert_eq!(
        parse(Format::Turtle, &bad, None).unwrap_err().span.start,
        bad.len() - 1
    );
    for s in [
        r#"<urn:s> <urn:p> "x"@en ."#,
        r#"<urn:s> <urn:p> "\q" ."#,
        r#"<x> <urn:p> <urn:o> ."#,
        r#"_:1 <urn:p> true ."#,
        "<urn:s>\n<urn:p> <urn:o> .",
        "<urn:s> <urn:p> <urn:o> . <urn:x> <urn:p> <urn:z> .",
    ] {
        assert!(parse(Format::NTriples, s.as_bytes(), None).is_err(), "{s}");
    }
    for s in [
        "@prefix ex: <urn:> . ex:a ex:p ex:x% .",
        "<urn:a> b:x 0 .",
        "BASE <urn:> <urn:s> <urn:p> << <urn:s> <urn:p> <urn:o> >> .",
        "<urn:s> <urn:p> [ <urn:p> <urn:x> ] .",
    ] {
        assert!(parse(Format::Turtle, s.as_bytes(), None).is_err(), "{s}");
    }
}

#[test]
fn quotas_charge_duplicate_and_expanded_graph_inputs() {
    let long = "a".repeat(MAX_TERM);
    let nt = format!("<urn:s> <urn:p> \"{long}\" .");
    assert!(parse(Format::NTriples, nt.as_bytes(), None).is_ok());
    let longer = nt.replace(&long, &(long.clone() + "a"));
    assert_eq!(
        parse(Format::NTriples, longer.as_bytes(), None)
            .unwrap_err()
            .code,
        "BudgetExceeded"
    );
    assert_eq!(
        parse(Format::JsonLd, &vec![b' '; MAX_DOCUMENT + 1], None)
            .unwrap_err()
            .code,
        "BudgetExceeded"
    );
    let triple = "<urn:s> <urn:p> <urn:o> .\n";
    let mut repeated = triple.repeat(MAX_TRIPLES);
    assert_eq!(
        parse(Format::NTriples, repeated.as_bytes(), None)
            .unwrap()
            .len(),
        MAX_TRIPLES
    );
    repeated.push_str(triple);
    assert_eq!(
        parse(Format::NTriples, repeated.as_bytes(), None)
            .unwrap_err()
            .code,
        "BudgetExceeded"
    );
    let nested = format!("{}{}", "[".repeat(33), "]".repeat(33));
    assert_eq!(
        parse(Format::JsonLd, nested.as_bytes(), None)
            .unwrap_err()
            .code,
        "BudgetExceeded"
    );
}
