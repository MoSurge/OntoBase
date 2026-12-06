//! R1 controls that require separately authenticated writes and separate documents.
use ontobase_cli_sdk::{
    Embedded,
    interop::{export_rdf, import_rdf},
    mcp::CallCancel,
    rdf::{
        self, Format, Span, Term, Triple,
        profile::{self, Assertion, Metadata},
    },
};
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_traits::*;
use std::collections::{BTreeMap, BTreeSet};

fn row(index: usize, private: bool) -> Assertion {
    let iri = |v: &str| Term::Iri(v.into());
    let meta = Metadata {
        id: iri(&format!("urn:assertion:{index}")),
        valid_start: 0,
        valid_end: None,
        confidence_bits: if private { 0x3c00 } else { 0x3801 },
        kind: FactKind::Stated,
        reported_trust: TrustTier::ExternalUntrusted,
        namespace: "public".into(),
        source_commit: 777,
        source: Some(iri(&format!("urn:sensor:{index}"))),
        policy_refs: if private {
            vec!["urn:ontobase:policy:tag:736563726574".into()]
        } else {
            vec![]
        },
        premises: vec![],
    };
    Assertion {
        triple: Triple {
            subject: iri("urn:node"),
            predicate: "urn:link".into(),
            object: iri("urn:target"),
        },
        metadata: Some(meta),
        span: Span {
            start: 0,
            end: 0,
            line: 1,
            column: 1,
        },
    }
}
fn model() -> OntologyDefinition {
    let mut m = OntologyDefinition::new(1, 1);
    m.tbox.predicates.insert(
        2,
        Property {
            name: "urn:link".into(),
            datatype: Datatype::Node,
            domain: None,
            range: None,
        },
    );
    m
}
async fn context(db: &Embedded, high: bool) -> AuthContext {
    let mut c = db.context("operator", "public", None, None).await.unwrap();
    if high {
        c.policy_tags.insert("secret".into());
    }
    c
}
async fn scoped(db: &Embedded, fmt: Format, high: bool) -> Vec<Assertion> {
    let bytes = export_rdf(db, context(db, high).await, fmt, false)
        .await
        .unwrap();
    profile::decode(&rdf::parse(fmt, &bytes, None).unwrap()).unwrap()
}
#[test]
fn distinct_sources_policies_and_blank_labels_roundtrip_in_every_carrier() {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap().block_on(async{
        let tmp=tempfile::tempdir().unwrap();let db=Embedded::open(tmp.path(),TenantId(7),"main").await.unwrap();
        db.define_schema(&model(),SchemaEpoch(0)).await.unwrap();
        let initial=vec![row(1,false),row(2,true)];
        let bytes=rdf::serialize(Format::NTriples,&profile::encode(&initial).unwrap()).unwrap();
        import_rdf(&db,&context(&db,true).await,Format::NTriples,&bytes,None,"sources",&CallCancel::default()).await.unwrap();
        for (key,doc) in [("first",b"_:same <urn:link> <urn:first> .".as_slice()),("second",b"_:same <urn:link> <urn:second> .".as_slice())]{
            import_rdf(&db,&context(&db,false).await,Format::NTriples,doc,None,key,&CallCancel::default()).await.unwrap();
        }
        for fmt in [Format::NTriples,Format::Turtle,Format::JsonLd]{
            let high=scoped(&db,fmt,true).await;let low=scoped(&db,fmt,false).await;
            let sources=|xs:&[Assertion]|->BTreeMap<_,_>{xs.iter().filter_map(|a|{let m=a.metadata.as_ref()?;Some((m.source.clone()?,(m.confidence_bits,m.policy_refs.clone(),m.source_commit)))}).collect()};
            assert_eq!(sources(&high),sources(&initial));
            assert_eq!(sources(&low),sources(&initial[..1]));
            let blanks=low.iter().filter(|a|matches!(a.triple.subject,Term::Blank(_))).map(|a|&a.triple.subject).collect::<BTreeSet<_>>();
            assert_eq!(blanks.len(),2);
            let target=tempfile::tempdir().unwrap();
            let restored=Embedded::open(target.path(),TenantId(7),"main").await.unwrap();
            restored.define_schema(&model(),SchemaEpoch(0)).await.unwrap();
            let doc=export_rdf(&db,context(&db,true).await,fmt,false).await.unwrap();
            import_rdf(&restored,&context(&restored,true).await,fmt,&doc,None,"restore",&CallCancel::default()).await.unwrap();
            drop(restored);
            let reopened=Embedded::open(target.path(),TenantId(7),"main").await.unwrap();
            for privilege in [false,true]{
                let a=scoped(&reopened,fmt,privilege).await;
                assert_eq!(sources(&a),sources(if privilege{&high}else{&low}));
            }
            println!("{fmt:?} two same-label documents=2 public_sources=1 privileged_sources=2 durable_policy_deltas=0");
        }
    });
}

#[test]
fn a_native_edge_uses_external_names_only_for_their_authorized_lifetime() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            use ontobase_cli_sdk::interop::sparql_with_view;
            let tmp = tempfile::tempdir().unwrap();
            let db = Embedded::open(tmp.path(), TenantId(7), "main")
                .await
                .unwrap();
            let mut schema = model();
            schema.tbox.predicates.insert(
                3,
                Property {
                    name: "urn:native".into(),
                    datatype: Datatype::Node,
                    domain: None,
                    range: None,
                },
            );
            db.define_schema(&schema, SchemaEpoch(0)).await.unwrap();
            let mut claim = row(1, false);
            claim.metadata.as_mut().unwrap().valid_end = Some(5);
            let doc =
                rdf::serialize(Format::NTriples, &profile::encode(&[claim]).unwrap()).unwrap();
            let start = context(&db, false).await;
            let commit = import_rdf(
                &db,
                &start,
                Format::NTriples,
                &doc,
                None,
                "scoped-name",
                &CallCancel::default(),
            )
            .await
            .unwrap()
            .commit;
            let journal = db
                .host()
                .storage()
                .next_rdf_stated_commit(db.branch(), Some(start.snapshot.commit), commit)
                .await
                .unwrap()
                .unwrap();
            let mut native = journal.members[0].change.clone();
            native.fact.predicate = PredId::new(3);
            native.fact.valid = ValidInterval::new(TimestampNs(0), Some(TimestampNs(10))).unwrap();
            native.fact.handle.id = FactId::new(7, 777).unwrap();
            native.fact.handle.trust = TrustTier::SystemVerified;
            db.write(
                WriteBatch {
                    changes: vec![native],
                    properties: vec![],
                },
                Default::default(),
                None,
            )
            .await
            .unwrap();
            for view in [GovernanceView::Global, GovernanceView::AuthorizedDomain] {
                let ctx = context(&db, false).await;
                let q = "SELECT ?v WHERE { <urn:node> <urn:native> ?v }";
                let hist = sparql_with_view(&db, ctx.clone(), q, view).await.unwrap();
                let rows = hist["rows"].as_array().unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(
                    (&rows[0]["valid_start_ns"], &rows[0]["valid_end_ns"]),
                    (&serde_json::json!("0"), &serde_json::json!("5"))
                );
                assert_eq!(rows[0]["trust"], "external_untrusted");
                for t in [0, 4, 5, 9] {
                    let mut point = ctx.clone();
                    point.snapshot.valid_at = Some(TimestampNs(t));
                    let result = sparql_with_view(&db, point, q, view).await.unwrap();
                    assert_eq!(result["rows"].as_array().unwrap().len(), usize::from(t < 5));
                }
            }
        });
}
