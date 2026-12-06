use super::*;
use ontobase_cli_sdk::{Embedded, mcp::RdfImport, rdf::Format};

#[test]
fn scope_bound_w3c_and_approved_import_on_both_transports() {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let temp = tempfile::tempdir().unwrap();
    let db = Arc::new(Embedded::open(temp.path(), TENANT, "main").await.unwrap());
    let mut declaration = OntologyDefinition::new(1, 1);
    for (id, name) in [(1, "type"), (2, "link")] {
        declaration.tbox.predicates.insert(
            id,
            Property {
                name: format!("urn:{name}"),
                datatype: Datatype::Node,
                range: None,
                domain: None,
            },
        );
    }
    let epoch = db
        .define_schema(&declaration, SchemaEpoch(0))
        .await
        .unwrap();
    db.wait(epoch, Duration::from_secs(15)).await.unwrap();
    let service = Arc::new(
        DecisionService::new(db.host())
            .with_w3c(db.clone())
            .unwrap(),
    );
    let ctx = db
        .context("operator", "records", Some(epoch), None)
        .await
        .unwrap();
    let caller = external();
    let import = RdfImport {
        format: Format::NTriples,
        bytes: Bytes::from_static(b"<urn:a> <urn:link> <urn:b> ."),
        base: None,
        key: "abc".into(),
    };
    let staged = service
        .offer_rdf_import(&caller, &ctx, import.clone())
        .await
        .unwrap();
    assert!(
        service
            .offer_rdf_import(
                &Caller::external(TENANT, "reader", "records", Default::default()),
                &ctx,
                import
            )
            .await
            .is_err()
    );
    let args = json!({"artifact_handle":staged["artifact_handle"],"action":"import_rdf","idempotency_key":"abc","approval_ticket":true});
    let mut ticket = Value::Null;
    for http in [false, true] {
        let mut client = Client::with_service(service.clone(), http).await;
        let discovery = client.call(request(1, "server/discover", json!({}))).await;
        assert!(
            discovery["result"]["capabilities"]["experimental"]["io.ontobase/w3c-v1"].is_object()
        );
        let old = request(
            2,
            "ontobase/w3c",
            json!({"commit":epoch.0.to_string(),"operation":{"op":"sparql","source":"ASK { <urn:a> <urn:link> ?b }"}}),
        );
        let issued = client.call(old).await;
        let handle = issued["result"]["structuredContent"]["artifact_handle"]
            .as_str()
            .unwrap();
        let mut operation = json!({"op":"read_chunk","handle":handle,"offset":0,"length":65536});
        let req = |op: Value, e: CommitEpoch| {
            request(
                3,
                "ontobase/w3c",
                json!({"commit":e.0.to_string(),"operation":op}),
            )
        };
        let chunk = client.call(req(operation.clone(), epoch)).await;
        for view in ["global", "authorized_domain"] {
            let scoped_query = json!({"op":"sparql","source":"ASK { <urn:a> <urn:link> ?b }","consistency_view":view});
            let scoped = client.call(req(scoped_query, epoch)).await;
            assert!(
                scoped["result"]["structuredContent"]["artifact_handle"].is_string(),
                "{scoped}"
            );
        }
        let invalid_view = json!({"op":"export_rdf","format":"nt","consistency_view":"unknown"});
        assert!(
            client
                .call(req(invalid_view, epoch))
                .await
                .get("error")
                .is_some()
        );
        let mut switch_view = operation.clone();
        switch_view["consistency_view"] = json!("global");
        assert!(
            client
                .call(req(switch_view, epoch))
                .await
                .get("error")
                .is_some()
        );
        let bytes = URL_SAFE_NO_PAD
            .decode(
                chunk["result"]["structuredContent"]["data_base64url"]
                    .as_str()
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap()["value"],
            false
        );
        assert!(
            client
                .call(req(operation.clone(), CommitEpoch(epoch.0 + 1)))
                .await["result"]["isError"]
                == true
        );
        operation["path"] = json!("client-path");
        assert!(
            client
                .call(req(operation.clone(), epoch))
                .await
                .get("error")
                .is_some()
        );
        operation.as_object_mut().unwrap().remove("path");
        operation["handle"] = json!("0".repeat(64));
        assert!(client.call(req(operation, epoch)).await["result"]["isError"] == true);
        let public = client.tool(4, "onto_invoke_action", args.clone()).await;
        assert_eq!(public["status"], "hitl_approval_required");
        if !ticket.is_null() {
            assert_eq!(ticket, public["ticket"]["id"]);
        }
        ticket = public["ticket"]["id"].clone();
        assert_eq!(
            db.context("operator", "records", None, None)
                .await
                .unwrap()
                .snapshot
                .commit,
            epoch
        );
    }
    let control = ActionControl::new(Duration::from_secs(20));
    let officer = db
        .context("approval-officer", "records", Some(epoch), None)
        .await
        .unwrap();
    let ticket = ticket.as_str().unwrap();
    let foreign = ApprovalAuthority::default().attest(ticket.into(), officer.clone());
    assert!(matches!(
        service.resume_archive_approved(&foreign, &control).await,
        Err(Error::PermissionDenied)
    ));
    let approved = service
        .archive_approval_authority()
        .attest(ticket.into(), officer);
    let receipt = service
        .resume_archive_approved(&approved, &control)
        .await
        .unwrap();
    assert_eq!(
        service
            .resume_archive_approved(&approved, &control)
            .await
            .unwrap(),
        receipt
    );
    let published = CommitEpoch(receipt["commit"].as_str().unwrap().parse().unwrap());
    db.wait(published, Duration::from_secs(10)).await.unwrap();
    for http in [false, true] {
        let mut client = Client::with_service(service.clone(), http).await;
        let query = request(
            5,
            "ontobase/w3c",
            json!({"commit":published.0.to_string(),"operation":{"op":"export_rdf","format":"nt"}}),
        );
        let issued = client.call(query).await;
        let handle = &issued["result"]["structuredContent"]["artifact_handle"];
        let chunk=client.call(request(6,"ontobase/w3c",json!({"commit":published.0.to_string(),"operation":{"op":"read_chunk","handle":handle,"offset":0,"length":65536}}))).await;
        let bytes = URL_SAFE_NO_PAD
            .decode(
                chunk["result"]["structuredContent"]["data_base64url"]
                    .as_str()
                    .unwrap(),
            )
            .unwrap();
        assert!(
            String::from_utf8(bytes)
                .unwrap()
                .contains("<urn:a> <urn:link> <urn:b>")
        );
    }
    let branch = db.branch().clone();
    let mem = Arc::new(memory::Memory::new(branch.clone(), &model()));
    let other = seed::<true>(mem.clone(), mem, branch, false).await;
    assert!(
        DecisionService::new(other.host.clone())
            .with_w3c(db)
            .is_err()
    );
    for http in [false, true] {
        let mut client = Client::open(&other, http).await;
        let discovery = client.call(request(1, "server/discover", json!({}))).await;
        assert!(
            discovery["result"]["capabilities"]["experimental"]["io.ontobase/w3c-v1"].is_null()
        );
        let failed = client
            .call(request(
                2,
                "ontobase/w3c",
                json!({"commit":"2","operation":{"op":"export_rdf","format":"nt"}}),
            ))
            .await;
        assert_eq!(failed["error"]["code"], -32601);
    }
}
