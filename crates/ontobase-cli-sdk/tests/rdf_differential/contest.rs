use super::*;
use ontobase_cli_sdk::{
    interop::export_rdf_with_view,
    rdf::{self, RDF_TYPE, Term},
};

// Each invocation exercises one public and one protected assertion at the same historical
// instant. Keep the input declarations for all three entities public: only the competing
// value/class assertion is secret, so a missing answer cannot come from an absent anchor.
async fn contest(disjoint: bool) {
    let dir = tempfile::tempdir().unwrap();
    let db = Embedded::open(dir.path(), TENANT, "main").await.unwrap();
    let mut model = schema();
    let left = ontobase_id::ConceptId::new(TENANT.0, 1).unwrap();
    let right = ontobase_id::ConceptId::new(TENANT.0, 2).unwrap();
    let public_class = "urn:ontobase:schema:v1:class:5075626c6963";
    let (role, predicate) = if disjoint {
        let class_key = |c: ontobase_id::ConceptId| u64::from_be_bytes(c.to_be_bytes());
        model.tbox.classes.insert(class_key(left), "Public".into());
        model.tbox.classes.insert(class_key(right), "Other".into());
        model
            .tbox
            .disjoint_classes
            .push((class_key(left), class_key(right)));
        (model.abox.type_predicate, RDF_TYPE.to_owned())
    } else {
        model.rbox.functional.insert(P);
        (P, iri("knows"))
    };
    db.define_schema(&model, SchemaEpoch(0)).await.unwrap();
    let seed = (1..=3)
        .map(|i| {
            format!(
                "<urn:q1:n{i}> <{}> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
                iri("mark")
            )
        })
        .collect::<String>();
    let admin = db.context("operator", "default", None, None).await.unwrap();
    import_rdf(
        &db,
        &admin,
        Format::NTriples,
        seed.as_bytes(),
        None,
        "contest-names",
        &CallCancel::default(),
    )
    .await
    .unwrap();
    let admin = db.context("operator", "default", None, None).await.unwrap();
    let mut marks = raw_scan(&db.session(admin).await.unwrap(), MARK).await;
    marks.sort_by_key(|r| r.o.clone());
    let nodes: Vec<_> = marks
        .iter()
        .map(|r| {
            NodeId::from_be_bytes(u64::from_str_radix(&r.s, 16).unwrap().to_be_bytes()).unwrap()
        })
        .collect();
    assert_eq!(nodes.len(), 3);
    let subject = nodes[0];
    let objects = if disjoint {
        [NodeId::Concept(left), NodeId::Concept(right)]
    } else {
        [nodes[1], nodes[2]]
    };
    let public = write(
        &db,
        vec![fact(
            31,
            subject,
            role,
            EncodedValue::node(objects[0]),
            2,
            9,
            false,
        )],
    )
    .await;
    let secret = write(
        &db,
        vec![fact(
            32,
            subject,
            role,
            EncodedValue::node(objects[1]),
            2,
            9,
            true,
        )],
    )
    .await;
    let (pattern, condition, params, object) = if disjoint {
        ("(a:Public)", "", BTreeMap::new(), public_class)
    } else {
        (
            "(a)-[:knows]->(b)",
            " WHERE b=$obj",
            BTreeMap::from([("obj".into(), json!(node_hex(nodes[1])))]),
            "urn:q1:n2",
        )
    };
    let gql = format!("MATCH {pattern}{condition} RETURN a");
    let pgq = format!("SELECT * FROM GRAPH_TABLE(g MATCH {pattern}{condition} COLUMNS(a))");
    let sparql = format!("SELECT ?s WHERE {{ ?s <{predicate}> <{object}> . }}");
    let wanted_id = format!(
        "{:016x}",
        u64::from_be_bytes(FactId::new(TENANT.0, 31).unwrap().to_be_bytes())
    );
    let mut evaluations = 0;
    for epoch in [public, secret] {
        for staff in [false, true] {
            let mut ctx = db
                .context("reader", "default", Some(epoch), Some(TimestampNs(4)))
                .await
                .unwrap();
            if staff {
                ctx.policy_tags.insert("staff".into());
            }
            for view in [GovernanceView::Global, GovernanceView::AuthorizedDomain] {
                let expected = usize::from(
                    epoch == public || (!staff && view == GovernanceView::AuthorizedDomain),
                );
                let session = db.session_with_view(ctx.clone(), view).await.unwrap();
                let rows = raw_scan(&session, role).await;
                let native: Vec<_> = rows
                    .iter()
                    .filter(|r| r.o == node_hex(objects[0]))
                    .collect();
                assert_eq!(native.len(), expected);
                for row in native {
                    assert_eq!(row.s, node_hex(subject));
                    assert_eq!((&row.id, row.lo, row.hi), (&wanted_id, 4, Some(5)));
                }
                for (d, text) in [(Dialect::Pgq, &pgq), (Dialect::Gql, &gql)] {
                    let result = db
                        .query_with_view(ctx.clone(), d, text, &params, view)
                        .await
                        .unwrap();
                    assert_eq!(result.rows.len(), expected, "{text} {view:?} staff={staff}");
                    for r in result.rows {
                        assert_eq!(r.values, [json!(node_hex(subject))]);
                        assert_eq!(
                            (&*r.valid_start_ns, r.valid_end_ns.as_deref()),
                            ("4", Some("5"))
                        );
                        assert_eq!(
                            r.witnesses
                                .into_iter()
                                .map(|w| w.fact_id)
                                .collect::<Vec<_>>(),
                            [wanted_id.as_str()]
                        );
                    }
                }
                let result = sparql_with_view(&db, ctx.clone(), &sparql, view)
                    .await
                    .unwrap();
                let found = result["rows"].as_array().unwrap();
                assert_eq!(found.len(), expected, "{sparql} {view:?} staff={staff}");
                for r in found {
                    assert_eq!(r["bindings"]["s"]["iri"], "urn:q1:n1");
                    assert_eq!(r["valid_start_ns"], "4");
                    assert_eq!(r["valid_end_ns"], "5");
                    let witnesses = r["witnesses"].as_array().unwrap();
                    assert_eq!(witnesses.len(), 1);
                    assert_eq!(witnesses[0]["fact_id"], wanted_id);
                }
                let bytes = export_rdf_with_view(&db, ctx.clone(), Format::NTriples, true, view)
                    .await
                    .unwrap();
                let triples = rdf::parse(Format::NTriples, &bytes, None).unwrap();
                let assertions = rdf::profile::decode(&triples).unwrap();
                let wanted: Vec<_> = assertions
                    .iter()
                    .filter(|a| {
                        a.triple.predicate == predicate
                            && a.triple.object == Term::Iri(object.into())
                    })
                    .collect();
                assert_eq!(wanted.len(), expected, "export {view:?} staff={staff}");
                for row in wanted {
                    assert_eq!(row.triple.subject, Term::Iri("urn:q1:n1".into()));
                    let meta = row.metadata.as_ref().unwrap();
                    assert_eq!((meta.valid_start, meta.valid_end), (4, Some(5)));
                    assert_eq!(meta.kind, FactKind::Stated);
                    assert_eq!(meta.confidence_bits, Confidence::ONE.to_bits());
                }
                evaluations += 5;
                println!(
                    "Q1-conflict disjoint={disjoint} competing={} E={} staff={staff} view={view:?} Native/PGQ/GQL/SPARQL/NTriples={expected}/{expected}/{expected}/{expected}/{expected}",
                    epoch == secret,
                    epoch.0
                );
            }
        }
    }
    assert_eq!(evaluations, 40);
}

#[test]
fn hidden_competitor_governance_at_all_five_boundaries() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            contest(false).await;
            contest(true).await;
        });
}
