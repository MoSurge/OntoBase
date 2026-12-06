use ontobase_cli_sdk::{
    Embedded,
    interop::{export_rdf, import_rdf, sparql},
    mcp::CallCancel,
    rdf::{self, Format, Term, profile},
};
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_traits::*;
use std::{collections::BTreeSet, path::Path};

fn model() -> OntologyDefinition {
    let mut m = OntologyDefinition::new(1, 1);
    for (id, name, ty) in [
        (2, "urn:value", Datatype::Int64),
        (3, "urn:link", Datatype::Node),
        (4, "urn:label", Datatype::Utf8),
        (5, "urn:money", Datatype::Decimal128 { scale: 2 }),
        (6, "urn:clock", Datatype::TimestampNs),
    ] {
        m.tbox.predicates.insert(
            id,
            Property {
                name: name.to_owned(),
                datatype: ty,
                domain: None,
                range: None,
            },
        );
    }
    m
}
async fn fresh(path: &Path) -> Embedded {
    let db = Embedded::open(path, TenantId(7), "main").await.unwrap();
    db.define_schema(&model(), SchemaEpoch(0)).await.unwrap();
    db
}
async fn context(db: &Embedded) -> AuthContext {
    db.context("operator", "test", None, None).await.unwrap()
}

#[test]
fn independent_lexical_terms_survive_ordering_authorization_exchange_and_restart() {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async{
        let source=tempfile::tempdir().unwrap();let db=fresh(source.path()).await;
        let start=context(&db).await;
        let input=br#"@prefix x: <http://www.w3.org/2001/XMLSchema#> .
<urn:a> <urn:value> "01"^^x:integer, "1"^^x:integer .
<urn:a> <urn:link> <urn:b> .
<urn:b> <urn:label> "a long UTF-8 dictionary member" ."#;
        let receipt=import_rdf(&db,&start,Format::Turtle,input,None,"source",&CallCancel::default()).await.unwrap();
        let ctx=context(&db).await;
        assert_eq!(receipt.commit,ctx.snapshot.commit);
        assert_eq!(receipt,import_rdf(&db,&start,Format::Turtle,input,None,"source",&CallCancel::default()).await.unwrap());
        for ctx in [&ctx,&start]{
            let answer=sparql(&db,ctx.clone(),"SELECT DISTINCT ?v WHERE { <urn:a> <urn:value> ?v . FILTER (?v = 1) } ORDER BY ?v").await.unwrap();
            let values:BTreeSet<_>=answer["rows"].as_array().unwrap().iter().map(|r|r["bindings"]["v"]["literal"]["lexical"].as_str().unwrap()).collect();
            if ctx.snapshot.commit==receipt.commit{assert_eq!(values,BTreeSet::from(["1","01"]));}else{assert!(values.is_empty());}
        }
        for fmt in [Format::Turtle,Format::NTriples,Format::JsonLd]{
            let exported=export_rdf(&db,ctx.clone(),fmt,false).await.unwrap();
            let assertions=profile::decode(&rdf::parse(fmt,&exported,None).unwrap()).unwrap();
            assert_eq!(assertions.len(),4);assert!(assertions.iter().all(|a|a.metadata.as_ref().unwrap().reported_trust==TrustTier::ExternalUntrusted));
            let target=tempfile::tempdir().unwrap();let copy=fresh(target.path()).await;
            import_rdf(&copy,&context(&copy).await,fmt,&exported,None,"restore",&CallCancel::default()).await.unwrap();
            drop(copy);
            let copy=Embedded::open(target.path(),TenantId(7),"main").await.unwrap();
            let after=export_rdf(&copy,context(&copy).await,fmt,false).await.unwrap();
            assert_eq!(exported,after);
        }
        let docs=export_rdf(&db,ctx,Format::NTriples,false).await.unwrap();
        assert!(rdf::parse(Format::NTriples,&docs,None).unwrap().iter().any(|r|r.triple.object==Term::Iri("urn:b".to_owned())));
    });
}
