use super::*;
use ontobase_cli_sdk::memory_api::{LocalStreamConfig, MemoryOperations, MemoryRequest};
use ontobase_cli_sdk::wire::node_hex;
use serde_json::{Value, json};
use std::time::Duration;

fn request(v: Value) -> MemoryRequest {
    serde_json::from_value(v).unwrap()
}
fn config() -> LocalStreamConfig {
    serde_json::from_value(json!({"partition":"sensor-01","subject":node_hex(fact(1,false,10).fact.subject),"predicate":"00000007","on_hex":"100000000000000001","unit":"milli","version":1,"low":3,"high":7,"window_ns":2,"enter_ns":2,"recover_ns":2,"sample_period_ns":1,"max_sample_gap":4,"max_window_samples":16,"checkpoint_every":100})).unwrap()
}
async fn operator(db: &Embedded) -> AuthContext {
    let mut ctx = db
        .context("operator", "ns", None, Some(TimestampNs(10)))
        .await
        .unwrap();
    ctx.policy_tags.insert("memory-slot-authority".into());
    ctx
}
fn sample(seq: u64) -> MemoryRequest {
    request(
        json!({"op":"telemetry_submit","partition":"sensor-01","seq":seq.to_string(),"at_ns":seq.to_string(),"value":"9"}),
    )
}
fn read_receipt() -> MemoryRequest {
    request(json!({"op":"telemetry_receipt","partition":"sensor-01"}))
}

#[test]
fn bundle_memory_protocol_reopens_durable_unconfirmed_input_with_bound_authority() {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let dir=tempfile::tempdir().unwrap();let raw=tempfile::tempdir().unwrap();
        let db=Embedded::open(dir.path(),TenantId(1),"main").await.unwrap();
        let mut model=OntologyDefinition::new(1,1);
        model.tbox.predicates.insert(1,Property{name:"type".into(),datatype:Datatype::Node,domain:None,range:None});
        model.tbox.predicates.insert(7,Property{name:"reading".into(),datatype:Datatype::Int64,domain:None,range:None});model.functional_at_time.insert(7);
        db.define_schema(&model,SchemaEpoch(0)).await.unwrap();
        let c=ActionControl::new(Duration::from_secs(90));let api=MemoryOperations::default();let ctx=operator(&db).await;
        assert!(matches!(api.run(&db.host(),&ctx,read_receipt(),&c).await,Err(Error::Unsupported{..})));
        api.bind_local(&db.host(),&ctx,raw.path(),config(),&c).await.unwrap();
        assert!(matches!(api.run_public(&db.host(),&ctx,sample(0),&c).await,Err(Error::PermissionDenied)));
        api.allow_public_writes(&db.host(),&ctx,&c).await.unwrap();
        assert_eq!(api.run_public(&db.host(),&ctx,sample(0),&c).await.unwrap()["outcome"]["kind"],"buffered");
        let version=db.host().catalog().branch_version(db.branch()).await.unwrap();
        drop(api);drop(db);
        let db=Embedded::open(dir.path(),TenantId(1),"main").await.unwrap();
        let api=MemoryOperations::default();let ctx=operator(&db).await;
        api.bind_local(&db.host(),&ctx,raw.path(),config(),&c).await.unwrap();
        assert_eq!(api.run(&db.host(),&ctx,read_receipt(),&c).await.unwrap()["processed"],"0");
        assert_eq!(api.run(&db.host(),&ctx,sample(0),&c).await.unwrap()["outcome"]["kind"],"duplicate");
        assert!(matches!(api.run(&db.host(),&ctx,request(json!({"op":"telemetry_submit","partition":"sensor-01","seq":"0","at_ns":"0","value":"8"})),&c).await,Err(Error::IdempotencyConflict)));
        let mut hidden=ctx.clone();hidden.principal="other".into();
        assert!(matches!(api.run(&db.host(),&hidden,read_receipt(),&c).await,Err(Error::Unsupported{..})));
        let mut outputs=Vec::new();
        for n in 1..=5 {
            let ctx=operator(&db).await;outputs.push(api.run(&db.host(),&ctx,sample(n),&c).await.unwrap());
        }
        assert_eq!(outputs.iter().filter(|v|v["outcome"]["kind"]=="enter").count(),1);
        let after=db.host().catalog().branch_version(db.branch()).await.unwrap();
        assert_eq!(after.head.0,version.head.0+1);
        assert!(matches!(api.run(&db.host(),&ctx,read_receipt(),&c).await,Err(Error::Conflict{..})));
        assert!(serde_json::from_value::<MemoryRequest>(json!({"op":"telemetry_receipt","partition":"sensor-01","path":"x"})).is_err());
        let destdir=tempfile::tempdir().unwrap();
        let restore=Embedded::open(destdir.path(),TenantId(1),"main").await.unwrap();
        let sh=db.host(); let dh=restore.host();
        let limit=BundleLimits{max_objects:64,max_bytes:16<<20,max_chunk_bytes:65536};
        let archive=sh.storage().export_bundle(&after,limit).await.unwrap();
        let target=dh.catalog().branch_version(restore.branch()).await.unwrap();
        for o in &archive.objects {
            for offset in (0..o.length).step_by(65536){
                let bytes=sh.storage().read_bundle_chunk(&after,o,offset,(o.length-offset).min(65536) as u32).await.unwrap();
                dh.storage().stage_bundle_chunk(&target,&archive,BundleChunk{digest:o.digest,offset,bytes},limit).await.unwrap();
            }
        }
        dh.storage().import_bundle(&target,&archive,limit).await.unwrap();
        drop(sh);drop(dh);drop(restore);drop(api);drop(db);raw.close().unwrap();dir.close().unwrap();
        let restored=Embedded::open(destdir.path(),TenantId(1),"main").await.unwrap();
        let api=MemoryOperations::default();let new_raw=tempfile::tempdir().unwrap();let ctx=operator(&restored).await;
        api.bind_local(&restored.host(),&ctx,new_raw.path(),config(),&c).await.unwrap();
        assert_eq!(api.run(&restored.host(),&ctx,read_receipt(),&c).await.unwrap()["processed"],"5");
        assert_eq!(api.run(&restored.host(),&ctx,sample(5),&c).await.unwrap()["outcome"]["kind"],"duplicate");
        let next=api.run(&restored.host(),&ctx,sample(6),&c).await.unwrap();assert_eq!(next["processed"],"6");
        assert_eq!(restored.host().catalog().branch_version(restored.branch()).await.unwrap().head,after.head);
        eprintln!("bundled_raw_sequences=6 removed_original_raw_archives=1 recovered_processed=5 duplicate_replay=1 continued_processed=6 extra_transitions=0");
        eprintln!("raw_replay_after_restart=1 exact_duplicate=1 conflicting_duplicate=1 hidden_partition_disclosures=0 public_write_without_host_grant=denied observed_enters=1");
    });
}
