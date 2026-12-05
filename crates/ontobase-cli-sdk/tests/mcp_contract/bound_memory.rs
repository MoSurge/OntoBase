use super::*;
use ontobase_cli_sdk::memory_api::MemoryOperations;

#[test]
fn exposed_memory_operations_on_both_transports_and_plugin_stacks() {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap().block_on(async {
        let tmp=tempfile::tempdir().unwrap();
        let local=Arc::new(LocalStorage::open(tmp.path(),[PredId::new(3)]).unwrap());
        let branch=local.ensure_main(TENANT).unwrap();
        let schema=model();
        local.register_ontology(TENANT,&schema).unwrap();
        let mut next=local.read_manifest(&branch,None).await.unwrap();
        let expected_head=next.commit;
        next.schema=SchemaEpoch(1);
        next.commit.0+=1;
        local.commit_manifest(ManifestDelta{expected_head,next}).await.unwrap();
        let replacement=Arc::new(memory::Memory::new(branch.clone(),&schema));
        let cases=[
            seed::<false>(local.clone(),local,branch.clone(),false).await,
            seed::<true>(replacement.clone(),replacement,branch.clone(),false).await,
        ];
        let submit=|op| request(1,"ontobase/memory",json!({"commit":"2","valid_at":"0","operation":op}));
        for case in &cases {
            let service=Arc::new(DecisionService::new(case.host.clone())
                .with_memory(branch.clone(),Arc::new(MemoryOperations::default())));
            for http in [false,true] {
                let mut client=Client::with_service(service.clone(),http).await;
                let discovery=client.call(request(0,"server/discover",json!({}))).await;
                assert_eq!(discovery["result"]["capabilities"]["experimental"]["io.ontobase/memory-v1"]["method"],"ontobase/memory");
                let reply=client.call(submit(json!({"op":"memory_recall","fact_ids":[]}))).await;
                if reply["result"]["isError"]==true {
                    let err:Value=serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
                    assert_eq!(err["code"],"unsupported");
                } else {
                    assert_eq!(reply["result"]["structuredContent"],json!([]));
                }
                for (op,code) in [
                    (json!({"op":"telemetry_receipt","partition":"p"}),"unsupported"),
                    (json!({"op":"telemetry_submit","partition":"p","seq":"0","at_ns":"0","value":"9"}),"permission_denied")
                ] {
                    let r=client.call(submit(op)).await;
                    let err:Value=serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
                    assert_eq!(err["code"],code);
                }
                let forged=client.call(submit(json!({"op":"telemetry_receipt","partition":"p","path":"client"}))).await;
                assert_eq!(forged["error"]["code"],-32602);
            }
            assert_eq!(case.catalog.branch_version(&branch).await.unwrap().head,CommitEpoch(2));
        }
        println!("memory_plugin_stacks=2 protocols_per_stack=2 wire_checks=20 invalid_paths_rejected=4 head_changes=0");
    });
}
