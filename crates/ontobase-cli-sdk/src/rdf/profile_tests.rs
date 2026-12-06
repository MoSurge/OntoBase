use super::{
    profile::{Assertion, Metadata},
    *,
};
use ontobase_traits::{FactKind, TrustTier};

fn row(i: usize, s: &str) -> Assertion {
    Assertion {
        triple: Triple {
            subject: Term::Iri("urn:s".into()),
            predicate: "urn:p".into(),
            object: Term::Literal {
                lexical: s.into(),
                datatype: format!("{XSD}integer"),
            },
        },
        span: START,
        metadata: Some(Metadata {
            id: Term::Iri(format!("urn:assertion:{i}")),
            confidence_bits: 0x3801,
            valid_start: i64::MIN,
            valid_end: Some(i64::MAX),
            kind: FactKind::Stated,
            reported_trust: TrustTier::ExternalUntrusted,
            source_commit: u64::MAX,
            namespace: "public".into(),
            source: Some(Term::Iri(format!("urn:sensor:{i}"))),
            policy_refs: vec![format!("urn:policy:{i}")],
            premises: vec![],
        }),
    }
}

#[test]
fn distinct_members_and_lexicals_roundtrip_all_fields() {
    let first = row(0, "01");
    let mut second = row(1, "1");
    let mut third = row(2, "1");
    second.metadata.as_mut().unwrap().confidence_bits = 0x3c00;
    let m = third.metadata.as_mut().unwrap();
    m.namespace = "other".into();
    m.kind = FactKind::Inferred;
    m.reported_trust = TrustTier::SystemVerified;
    m.premises = vec![
        first.metadata.as_ref().unwrap().id.clone(),
        second.metadata.as_ref().unwrap().id.clone(),
    ];
    let all = [first, second, third];
    let graph = profile::encode(&all).unwrap();
    assert_eq!(graph.iter().filter(|t| t.predicate == "urn:p").count(), 2);
    for f in [Format::NTriples, Format::Turtle, Format::JsonLd] {
        let out = serialize(f, &graph).unwrap();
        let mut rows = parse(f, &out, None).unwrap();
        rows.push(rows[0].clone());
        let got = profile::decode(&rows).unwrap();
        assert_eq!(got.len(), all.len());
        for (actual, expected) in got.iter().zip(&all) {
            assert_eq!(actual.triple, expected.triple);
            assert_eq!(actual.metadata, expected.metadata);
        }
    }
}

#[test]
fn malformed_or_dangling_profile_rejects_entire_graph() {
    let graph = profile::encode(&[row(0, "1")]).unwrap();
    let run = |g: &[Triple]| {
        profile::decode(
            &g.iter()
                .map(|t| Statement {
                    triple: t.clone(),
                    span: START,
                })
                .collect::<Vec<_>>(),
        )
    };
    for p in [
        "urn:p",
        RDF_TYPE,
        "http://www.w3.org/1999/02/22-rdf-syntax-ns#subject",
        "urn:ontobase:rdf:v1:kind",
        "urn:ontobase:rdf:v1:confidenceBits",
        "urn:ontobase:rdf:v1:validStart",
    ] {
        let without = graph
            .iter()
            .filter(|t| t.predicate != p)
            .cloned()
            .collect::<Vec<_>>();
        assert!(run(&without).is_err(), "{p}");
    }
    let id = Term::Iri("urn:assertion:0".into());
    for (p, o) in [
        ("premise", Term::Iri("urn:missing".into())),
        ("policyRef", Term::Blank("label".into())),
        ("source", Term::Iri("urn:new:sensor".into())),
        ("bogus", Term::Iri("urn:foo".into())),
    ] {
        let mut bad = graph.clone();
        bad.push(Triple {
            subject: id.clone(),
            predicate: format!("{}{p}", profile::OB),
            object: o,
        });
        assert_eq!(run(&bad).unwrap_err().code, "InvalidReification");
    }
    let plain = Triple {
        subject: Term::Iri("urn:ordinary".into()),
        predicate: RDF_TYPE.into(),
        object: Term::Iri("http://www.w3.org/1999/02/22-rdf-syntax-ns#Statement".into()),
    };
    assert!(run(&[plain]).unwrap()[0].metadata.is_none());
}
