use super::super::{CallCancel, DecisionService};
use super::*;
use crate::{rdf, wire::node_hex};
use ontobase_metamodel::{
    ActionContract, ActionEncoder, ActionField, ActionWire, Datatype, OntologyDefinition, Property,
    Risk,
};

const GUEST: &[u8] = include_bytes!("../../../tests/fixtures/receipt.wasm");

fn action_model(class: NodeId) -> OntologyDefinition {
    let mut model = OntologyDefinition::new(1, 1);
    let owner = u64::from_be_bytes(class.to_be_bytes());
    model.tbox.classes.insert(owner, "urn:Record".into());
    for (id, iri, datatype) in [
        (1, rdf::RDF_TYPE, Datatype::Node),
        (2, "urn:link", Datatype::Node),
        (3, "urn:body", Datatype::Utf8),
        (4, "urn:same", Datatype::Node),
    ] {
        model.tbox.predicates.insert(
            id,
            Property {
                name: iri.into(),
                datatype,
                domain: None,
                range: None,
            },
        );
    }
    model.rbox.transitive.insert(2);
    model.rbox.same_as = Some(4);
    model.actions.push(ActionContract {
        name: "review".into(),
        input_class: owner,
        preconditions: vec![],
        risk: Risk::AutoCommit,
        module_digest: Some(*blake3::hash(GUEST).as_bytes()),
        wire: Some(ActionWire {
            encoder: ActionEncoder::OrderedBeV1,
            fields: vec![
                ActionField {
                    name: "stamp".into(),
                    datatype: Datatype::Int64,
                },
                ActionField {
                    name: "ok".into(),
                    datatype: Datatype::Bool,
                },
            ],
        }),
    });
    model
}

#[test]
fn query_evidence_controls_real_wasm_on_the_same_host_decision() {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap().block_on(async {
        let tmp=tempfile::tempdir().unwrap();
        let db=Arc::new(Embedded::open(tmp.path(),TenantId(7),"main").await.unwrap());
        let class=NodeId::Concept(ConceptId::new(7,1).unwrap());
        let focus=NodeId::Entity(ontobase_id::EntityId::new(7,1).unwrap());
        db.install_module(GUEST).unwrap();
        let model=action_model(class);
        db.define_schema(&model, SchemaEpoch(0)).await.unwrap();
        let native=serde_json::from_value(json!([{"op":"insert","fact_id":node_hex(NodeId::Fact(FactId::new(7,1).unwrap())),"subject":node_hex(focus),"predicate":"00000001","object":{"node":node_hex(class)},"valid_start_ns":"0"}])).unwrap();
        let ctl=CallCancel::default();
        db.write_inputs(native,"records",None,&ctl).await.unwrap();
        let input=b"<urn:passage> <urn:body> \"Please review this record\" .\n<urn:passage> <urn:link> <urn:b> .\n<urn:b> <urn:link> <urn:c> .\n<urn:alias> <urn:same> <urn:passage> .";
        let ctx=db.context("operator","records",None,None).await.unwrap();
        let input_commit=crate::interop::import_rdf(&db,&ctx,Format::NTriples,input,None,"external",&ctl).await.unwrap().commit;
        db.wait(input_commit,std::time::Duration::from_secs(10)).await.unwrap();
        let service=DecisionService::new(db.host()).with_w3c(db.clone()).unwrap();
        let point=db.context("operator","records",Some(input_commit),Some(TimestampNs(4))).await.unwrap();
        let public_type=format!("?record <{}> <urn:Record>",rdf::RDF_TYPE);
        let construct=format!("CONSTRUCT {{ {public_type} }} WHERE {{ {public_type} . <urn:passage> <urn:body> ?text }}");
        let native_ask=format!("ASK {{ {public_type} }}");
        let routes=[
            ("direct", "ASK { <urn:passage> <urn:body> ?value }"),
            ("inferred","ASK { <urn:passage> <urn:link> <urn:c> }"),
            ("alias","ASK { <urn:alias> <urn:body> ?text }"),
            ("construct",construct.as_str()),
            ("native-control",native_ask.as_str())
        ];
        for (event,(route,source)) in routes.into_iter().enumerate() {
            let external=route!="native-control";
            let result=crate::interop::sparql(&db,point.clone(),source).await.unwrap();
            let rows=result["rows"].as_array().or_else(||result["evidence"].as_array()).unwrap();
            assert!(!rows.is_empty(),"{route}: {result}");
            assert!(rows.iter().all(|row|row["trust"]==if external{"external_untrusted"}else{"user_direct"}),"{route}: {result}");
            let actor=Caller::from_host_event(TenantId(7),"operator","records",Default::default(),[event as u8;32],TrustTier::SystemVerified);
            let id=service.start(&actor,"main",Some(input_commit),TimestampNs(4),&ctl).await.unwrap();
            let descriptor=service.sparql_in_context(&actor,&id,source,GovernanceView::Global,&ctl).await.unwrap();
            assert_eq!(descriptor["artifact_handle"].as_str().unwrap().len(),64);
            let decision=service.entry(&actor,&id).await.unwrap();
            assert_eq!(decision.decision.lock().await.ctx.taint(),if external{TrustTier::ExternalUntrusted}else{TrustTier::UserDirect});
            let response=service.call(&actor,"onto_invoke_action",json!({"context_id":id,"action":"review","focus":node_hex(focus),"args":{"stamp":"2","ok":true},"idempotency_key":route}),&ctl).await.unwrap();
            let post=db.context("operator","records",None,None).await.unwrap().snapshot.commit;
            if external {
                assert_eq!(response["status"],"hitl_approval_required","{route}: {response}");
                assert_eq!(db.action_counters(),(0,0));
                assert_eq!(post,input_commit);
            } else {
                assert_eq!(response["status"],"completed","{response}");
                assert_eq!(db.action_counters(),(1,1));
                assert_eq!(post.0,input_commit.0+1);
            }
            println!("route={route} status={} wasm_calls_and_commit_attempts={:?} before={} after={}",response["status"],db.action_counters(),input_commit.0,post.0);
        }
    });
}

#[test]
fn expired_or_cross_caller_handle_fails_before_rendering() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let tmp = tempfile::tempdir().unwrap();
            let db = Arc::new(
                Embedded::open(tmp.path(), TenantId(1), "main")
                    .await
                    .unwrap(),
            );
            let ctx = db.context("reader", "books", None, None).await.unwrap();
            let caller = Caller::external(TenantId(1), "reader", "books", Default::default());
            let access = Access::new(db);
            let id = "a".repeat(64);
            let chunk = || Params {
                commit: ctx.snapshot.commit.0.to_string(),
                valid_at: None,
                context_id: None,
                _meta: Value::Null,
                operation: Operation::ReadChunk {
                    handle: id.clone(),
                    offset: 0,
                    length: 8,
                },
            };
            for expired in [false, true] {
                let entry = Entry {
                    caller: caller.clone(),
                    ctx: ctx.clone(),
                    expires: if expired {
                        Instant::now()
                    } else {
                        Instant::now() + TTL
                    },
                    digest: blake3::hash(b""),
                    projection: Projection::Query(
                        "this source must never be evaluated".into(),
                        GovernanceView::AuthorizedDomain,
                    ),
                };
                access
                    .handles
                    .lock()
                    .unwrap()
                    .insert(id.clone(), Arc::new(entry));
                if expired {
                    assert!(matches!(
                        access.run(&caller, chunk(), None).await,
                        Err(Error::PermissionDenied)
                    ));
                } else {
                    for other in [
                        Caller::external(TenantId(2), "reader", "books", Default::default()),
                        Caller::external(TenantId(1), "reader", "other", Default::default()),
                        Caller::external(TenantId(1), "stranger", "books", Default::default()),
                    ] {
                        assert!(matches!(
                            access.run(&other, chunk(), None).await,
                            Err(Error::PermissionDenied)
                        ));
                    }
                }
            }
        })
}
