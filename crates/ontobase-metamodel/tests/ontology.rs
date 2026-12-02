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
