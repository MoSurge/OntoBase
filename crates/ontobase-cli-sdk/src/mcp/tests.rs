use super::*;
use crate::Embedded;
use ontobase_metamodel::OntologyDefinition;

#[test]
fn expiration_retires_a_trusted_event() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let tmp = tempfile::tempdir().unwrap();
            let db = Embedded::open(tmp.path(), TenantId(7), "main")
                .await
                .unwrap();
            db.define_schema(&OntologyDefinition::new(1, 1), SchemaEpoch(0))
                .await
                .unwrap();
            let mut service = DecisionService::new(db.host());
            service.ttl = Duration::ZERO;
            let caller = Caller::from_host_event(
                TenantId(7),
                "operator",
                "default",
                Default::default(),
                [9; 32],
                TrustTier::UserDirect,
            );
            let cancel = CallCancel::default();
            let id = service
                .start(&caller, "main", None, TimestampNs(0), &cancel)
                .await
                .unwrap();
            assert!(matches!(
                service.entry(&caller, &id).await,
                Err(Error::PermissionDenied)
            ));
            assert!(matches!(
                service
                    .start(&caller, "main", None, TimestampNs(0), &cancel)
                    .await,
                Err(Error::PermissionDenied)
            ));
        })
}

#[test]
fn conditional_schema_and_strict_rpc_metadata() {
    let spec = schema::tool("onto_expand_context").unwrap();
    let output = json!({"context_id":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","status":"RootOverBudget","tokens":1,"tokenizer":"ontobase-utf8-byte-v1","context_ndjson":""});
    assert!(schema::check(&output, &spec["outputSchema"]).is_err());
    assert!(rpc::parse(br#"{"jsonrpc":"2.0","id":1,"id":2}"#).is_err());
    let msg = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":VERSION}}});
    assert_eq!(rpc::metadata_error(&msg).unwrap()["error"]["code"], -32602);
}
