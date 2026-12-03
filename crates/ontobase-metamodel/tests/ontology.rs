use ontobase_metamodel::{
    ActionContract, AnchorKind, Datatype, GrammarFormat, HierarchyBudget, Literal,
    MultimodalAnchor, NodeShape, OntologyDefinition, PathStep, Property, PropertyShape, Risk,
};
use ontobase_traits::{ConceptId, SchemaEpoch};

fn concept(i: u64) -> u64 {
    u64::from_be_bytes(ConceptId::new(0, i).unwrap().to_be_bytes())
}

#[test]
fn week12_same_as_omission_preserves_v1_bytes_and_role_must_be_an_object_property() {
    let schema = invoice();
    let bytes = schema.to_bytes().unwrap();
    assert!(!std::str::from_utf8(&bytes).unwrap().contains("same_as"));
    let mut decoded = OntologyDefinition::from_bytes(&bytes).unwrap();
    assert_eq!(decoded.to_bytes().unwrap(), bytes);
    for invalid in [1, 999] {
        decoded.rbox.same_as = Some(invalid);
        assert!(decoded.compile(HierarchyBudget::default()).is_err());
    }
    decoded.rbox.same_as = Some(7);
    decoded.tbox.predicates.insert(
        7,
        Property {
            name: "owl:sameAs".into(),
            datatype: Datatype::Node,
            domain: None,
            range: None,
        },
    );
    let v1 = decoded.to_bytes().unwrap();
    let enabled = OntologyDefinition::from_bytes(&v1).unwrap();
    assert_eq!(enabled.rbox.same_as, Some(7));
    assert!(enabled.compile(HierarchyBudget::default()).is_ok());
}

fn invoice() -> OntologyDefinition {
    let base = concept(1);
    let child = concept(2);
    let mut d = OntologyDefinition::new(9, 99);
    d.tbox
        .classes
        .extend([(base, "Document".into()), (child, "Invoice".into())]);
    d.tbox.subclass.push((child, base));
    d.tbox.predicates.insert(
        1,
        Property {
            name: "code\"".into(),
            datatype: Datatype::Utf8,
            domain: Some(base),
            range: None,
        },
    );
    d.tbox.predicates.insert(
        2,
        Property {
            name: "rank".into(),
            datatype: Datatype::Int64,
            domain: Some(child),
            range: None,
        },
    );
    d.cbox.shapes.push(NodeShape {
        id: "doc".into(),
        target_classes: vec![base],
        closed: true,
        properties: vec![
            PropertyShape {
                path: vec![PathStep::Forward(1)],
                min_count: Some(1),
                max_count: Some(1),
                allowed_values: Some(vec![
                    Literal::Utf8("A\"B".into()),
                    Literal::Utf8("C".into()),
                ]),
                ..Default::default()
            },
            PropertyShape {
                path: vec![PathStep::Forward(2)],
                min_count: Some(0),
                max_count: Some(2),
                min_inclusive: Some(Literal::Int64(-5)),
                max_inclusive: Some(Literal::Int64(12)),
                ..Default::default()
            },
        ],
        ..Default::default()
    });
    d.rbox.functional.insert(1);
    d.anchors.push(MultimodalAnchor {
        owner_class: child,
        predicate: 1,
        physical_model_id: None,
        model: "invoice-text".into(),
        kind: AnchorKind::FullText,
    });
    d.actions.push(ActionContract {
        name: "inspect".into(),
        input_class: child,
        preconditions: vec!["doc".into()],
        wire: None,
        module_digest: None,
        risk: Risk::ReadOnly,
    });
    d
}

#[test]
fn taxonomy_and_extraction_contract_survive_a_six_part_round_trip() {
    let definition = invoice();
    let bytes = definition.to_bytes().unwrap();
    let restored = OntologyDefinition::from_bytes(&bytes).unwrap();
    assert_eq!(restored.to_bytes().unwrap(), bytes);
    assert_eq!(restored.immutable_tbox().unwrap().epoch, SchemaEpoch(9));
    let model = restored.compile(HierarchyBudget::default()).unwrap();
    assert!(model.classes().is_subtype(concept(2), concept(1)));
    let export = |f| model.export_constrained_grammar(&[concept(2)], f).unwrap();
    let json: serde_json::Value = serde_json::from_str(&export(GrammarFormat::JsonSchema)).unwrap();
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/invoice.schema.json")).unwrap();
    assert_eq!(json, expected);
    let branch = &json["anyOf"][0];
    assert_eq!(branch["required"], serde_json::json!(["code\""]));
    assert_eq!(
        branch["properties"]["code\""]["items"]["enum"],
        serde_json::json!(["A\"B", "C"])
    );
    assert_eq!(branch["properties"]["rank"]["maxItems"], 2);
    let rules = export(GrammarFormat::XGrammar);
    assert!(
        rules
            .lines()
            .eq(include_str!("fixtures/invoice.ebnf").lines())
    );
    assert!(rules.starts_with("root ::= object0\n"));
    assert!(
        rules.contains(&serde_json::to_string(&serde_json::to_string("A\"B").unwrap()).unwrap())
    );
    assert!(rules.contains("[0-9]") && rules.contains("\"1\" ([0-2])"));
}

#[test]
fn invalid_references_and_unrepresentable_patterns_are_diagnostic() {
    let mut d = invoice();
    d.anchors[0].owner_class = concept(7);
    assert!(d.compile(Default::default()).is_err());
    d.anchors[0].owner_class = concept(1);
    let rule = &mut d.cbox.shapes[0].properties[0];
    rule.allowed_values = None;
    rule.pattern = Some(r"^\p{Greek}+$".into());
    let model = d.compile(Default::default()).unwrap();
    assert!(
        model
            .export_constrained_grammar(&[concept(2)], GrammarFormat::XGrammar)
            .is_err()
    );
    assert!(
        model
            .export_constrained_grammar(&[concept(42)], GrammarFormat::JsonSchema)
            .is_err()
    );
    d.format_version = 2;
    assert!(OntologyDefinition::from_bytes(&d.to_bytes().unwrap()).is_err());
}

fn extraction_types() -> OntologyDefinition {
    let mut definition = OntologyDefinition::new(1, 99);
    definition.tbox.classes.insert(concept(1), "Sample".into());
    for (i, (name, datatype)) in [
        ("count", Datatype::Int64),
        ("instant", Datatype::TimestampNs),
        ("money", Datatype::Decimal128 { scale: 2 }),
        ("peer", Datatype::Node),
        ("score", Datatype::Float64),
        ("signal", Datatype::Bool),
        ("text", Datatype::Utf8),
    ]
    .into_iter()
    .enumerate()
    {
        definition.tbox.predicates.insert(
            i as u32 + 1,
            Property {
                name: name.to_owned(),
                datatype,
                domain: Some(concept(1)),
                range: None,
            },
        );
    }
    definition
}

#[test]
fn typed_extraction_rejects_collisions_before_creating_terms() {
    let m = extraction_types().compile(Default::default()).unwrap();
    let decode = |text: &str| m.decode_extraction(concept(1), text.as_bytes());
    let values = decode(r#"{"count":[-9223372036854775808,9223372036854775807],"money":["123"],"instant":[-3],"text":["中"],"peer":["0200000000000001"],"signal":[false],"score":[-0.0]}"#).unwrap();
    assert_eq!(
        values[&1],
        [Literal::Int64(i64::MIN), Literal::Int64(i64::MAX)]
    );
    assert_eq!(values[&2], [Literal::TimestampNs(-3)]);
    assert_eq!(values[&3], [Literal::Decimal128("123".into())]);
    assert_eq!(values[&4], [Literal::Node(0x0200000000000001)]);
    assert!(matches!(&values[&5][..], [Literal::Float64(v)] if v.to_bits() == 0));
    assert_eq!(values[&6], [Literal::Bool(false)]);
    assert_eq!(values[&7], [Literal::Utf8("中".into())]);
    for invalid in [
        r#"{"count":[9223372036854775808]}"#,
        r#"{"instant":["1"]}"#,
        r#"{"count":[1.0]}"#,
        r#"{"count":[1,1]}"#,
        r#"{"count":1}"#,
        r#"{"score":[0,-0.0]}"#,
        r#"{"score":[1,1e0]}"#,
        r#"{"money":["0123"]}"#,
        r#"{"money":["-0"]}"#,
        r#"{"money":[1.23]}"#,
        r#"{"money":["100000000000000000000000000000000000000"]}"#,
        r#"{"peer":["ff00000000000001"]}"#,
        r#"{"peer":["020000000000000A"]}"#,
        r#"{"signal":[null]}"#,
        r#"{"text":["a","\u0061"]}"#,
        r#"{"age":[]}"#,
        r#"{"text":[],"te\u0078t":["a"]}"#,
        r#"{} {}"#,
        r#"[]"#,
    ] {
        assert!(decode(invalid).is_err(), "{invalid}");
    }
    assert!(m.decode_extraction(concept(2), b"{}").is_err());
    assert!(
        m.decode_extraction(concept(1), &vec![b' '; (1 << 20) + 1])
            .is_err()
    );
}

#[test]
fn extraction_enforces_inherited_domain_shape_and_format_compatibility() {
    use ontobase_metamodel::extraction::GrammarFormat as V2;
    let mut definition = invoice();
    definition.tbox.predicates.insert(
        42,
        Property {
            name: "unlisted".into(),
            datatype: Datatype::Utf8,
            domain: Some(concept(1)),
            range: None,
        },
    );
    let m = definition.compile(Default::default()).unwrap();
    let decode = |class, s: &str| m.decode_extraction(class, s.as_bytes());
    assert!(decode(concept(2), r#"{"rank":[-5,12],"code\"":["A\"B"]}"#).is_ok());
    for s in [
        r#"{}"#,
        r#"{"code\"":["C","C"]}"#,
        r#"{"code\"":["bad"]}"#,
        r#"{"code\"":["C"],"rank":[-6]}"#,
        r#"{"code\"":["C"],"unlisted":[]}"#,
    ] {
        assert!(decode(concept(2), s).is_err(), "{s}");
    }
    assert!(decode(concept(1), r#"{"code\"":["C"],"rank":[0]}"#).is_err());
    for (old, new) in [
        (GrammarFormat::JsonSchema, V2::JsonSchema),
        (GrammarFormat::XGrammar, V2::XGrammar),
    ] {
        assert_eq!(
            m.export_constrained_grammar(&[concept(2)], old).unwrap(),
            m.export_extraction_grammar(&[concept(2)], new).unwrap()
        );
    }
    let lark = m
        .export_extraction_grammar(&[concept(2)], V2::LLGuidance)
        .unwrap();
    assert!(lark.starts_with("%llguidance {}\nstart: object0\n"));
}

#[test]
fn extraction_grammars_omit_host_owned_roles_even_on_open_shapes() {
    use ontobase_metamodel::{ExtractionMapping, extraction::GrammarFormat as V2};
    let mut d = extraction_types();
    d.extraction = Some(ExtractionMapping {
        identity: 7,
        source: 31,
        witness: 32,
        pending: 33,
        conflict: 34,
    });
    d.rbox.same_as = Some(35);
    for (id, name) in [
        (31, "origin"),
        (32, "witness"),
        (33, "pending"),
        (34, "conflict"),
        (35, "sameAs"),
        (99, "type"),
    ] {
        d.tbox.predicates.insert(
            id,
            Property {
                name: name.into(),
                datatype: Datatype::Node,
                domain: None,
                range: None,
            },
        );
    }
    let m = d.compile(Default::default()).unwrap();
    for format in [V2::LLGuidance, V2::JsonSchema, V2::XGrammar] {
        let wire = m.export_extraction_grammar(&[concept(1)], format).unwrap();
        for private in ["origin", "witness", "pending", "conflict", "sameAs"] {
            assert!(!wire.contains(private), "{format:?}: {private}");
        }
    }
    for name in ["origin", "witness", "pending", "conflict", "sameAs", "type"] {
        let doc = format!(r#"{{"{name}":["0200000000000001"]}}"#);
        assert!(m.decode_extraction(concept(1), doc.as_bytes()).is_err());
    }
}

#[test]
#[ignore = "release: official LLGuidance 1.9.1 token-mask interoperability"]
fn official_llguidance_consumes_rust_exports() {
    use ontobase_metamodel::extraction::GrammarFormat::LLGuidance;
    use std::{
        io::Write,
        path::Path,
        process::{Command, Stdio},
    };
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/validation/phase1/sprint9");
    let invoice = invoice().compile(Default::default()).unwrap();
    let scalars = extraction_types().compile(Default::default()).unwrap();
    let grammars = serde_json::json!({
        "invoice": invoice.export_extraction_grammar(&[concept(2)], LLGuidance).unwrap(),
        "scalars": scalars.export_extraction_grammar(&[concept(1)], LLGuidance).unwrap(),
    });
    let python = std::env::var_os("ONTOBASE_LLG_PYTHON").unwrap_or_else(|| "python".into());
    let mut child = Command::new(python)
        .arg("-I")
        .arg(base.join("llguidance_acceptance.py"))
        .stdin(Stdio::piped())
        .spawn()
        .expect("start the isolated consumer");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(grammars.to_string().as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
}
