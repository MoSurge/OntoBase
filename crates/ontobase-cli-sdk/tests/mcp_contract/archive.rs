use super::*;
use ontobase_cli_sdk::{
    Embedded,
    archive::{Archives, Operation},
};

#[test]
fn scope_bound_archives_over_both_transports_and_plugin_stacks() {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let tmp = tempfile::tempdir().unwrap();
            let db = Embedded::open(tmp.path(), TENANT, "main").await.unwrap();
            let epoch = db.define_schema(&model(), SchemaEpoch(0)).await.unwrap();
            db.wait(epoch, Duration::from_secs(15)).await.unwrap();
            let branch = db.branch().clone();
            let service =
                Arc::new(DecisionService::new(db.host()).with_archive_branch(branch.clone()));
            let ctx = db
                .context("operator", "records", Some(epoch), None)
                .await
                .unwrap();
            let sessions = Archives::default();
            let control = ActionControl::new(Duration::from_secs(20));
            let issued = sessions
                .run(&db.host(), &ctx, Operation::ExportBundle {}, &control)
                .await
                .unwrap();
            let id = issued["handle"].as_str().unwrap().to_owned();
            for mut wrong in [ctx.clone(), ctx.clone()].into_iter().enumerate() {
                if wrong.0 == 0 {
                    wrong.1.namespace = "other".into();
                } else {
                    wrong.1.principal = "reader".into();
                }
                assert!(matches!(
                    sessions
                        .run(
                            &db.host(),
                            &wrong.1,
                            Operation::Close { handle: id.clone() },
                            &control
                        )
                        .await,
                    Err(Error::PermissionDenied)
                ));
            }
            for http in [false, true] {
                let mut c = Client::with_service(service.clone(), http).await;
                let call = |op: Value| {
                    request(
                        91,
                        "ontobase/archive",
                        json!({"commit":epoch.0.to_string(),"operation":op}),
                    )
                };
                let discovery = c.call(request(90, "server/discover", json!({}))).await;
                assert!(
                    discovery["result"]["capabilities"]["experimental"]["io.ontobase/archive-v1"]
                        .is_object()
                );
                let result = c.call(call(json!({"op":"export_bundle"}))).await;
                let body = &result["result"]["structuredContent"];
                assert!(body["root"].is_string(), "{result}");
                for field in ["path", "lease"] {
                    let mut op = json!({"op":"export_bundle"});
                    op[field] = json!("client supplied");
                    assert_eq!(c.call(call(op)).await["error"]["code"], -32602);
                }
                let closed = c
                    .call(call(json!({"op":"close","handle":body["handle"]})))
                    .await;
                assert!(closed["result"]["structuredContent"].is_object());
                assert_eq!(
                    c.call(call(json!({"op":"close","handle":body["handle"]})))
                        .await["result"]["isError"],
                    true
                );
            }
            let mem = Arc::new(memory::Memory::new(branch.clone(), &model()));
            let other = seed::<true>(mem.clone(), mem, branch.clone(), false).await;
            let scoped = Arc::new(DecisionService::new(other.host).with_archive_branch(branch));
            for http in [false, true] {
                let mut c = Client::with_service(scoped.clone(), http).await;
                let result = c
                    .call(request(
                        0,
                        "ontobase/archive",
                        json!({"commit":"2","operation":{"op":"export_bundle"}}),
                    ))
                    .await;
                let err: Value =
                    serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap())
                        .unwrap();
                assert_eq!(err["code"], "unsupported");
            }
        });
}
fn run_admin(f: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}
#[test]
fn archive_public_transports_require_host_approval_and_replay_original_receipt() {
    run_admin(archive_public_transports_require_host_approval_and_replay_original_receipt_body());
}
async fn archive_public_transports_require_host_approval_and_replay_original_receipt_body() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Embedded::open(tmp.path(), TENANT, "main").await.unwrap();
    let epoch = db.define_schema(&model(), SchemaEpoch(0)).await.unwrap();
    db.wait(epoch, Duration::from_secs(15)).await.unwrap();
    let branch = db.branch().clone();
    let service = Arc::new(DecisionService::new(db.host()).with_archive_branch(branch.clone()));
    let ctrl = ActionControl::new(Duration::from_secs(30));
    let request_op = |op: Value| {
        request(
            9,
            "ontobase/archive",
            json!({"commit":epoch.0.to_string(),"operation":op}),
        )
    };
    let ctx = db
        .context("operator", "records", Some(epoch), None)
        .await
        .unwrap();
    let officer = db
        .context("approval-officer", "records", Some(epoch), None)
        .await
        .unwrap();
    let mut saved = None;
    for http in [false, true] {
        let mut client = Client::with_service(service.clone(), http).await;
        let proposal = client.call(request_op(json!({"op":"export_lake"}))).await;
        let handle = proposal["result"]["structuredContent"]["artifact_handle"]
            .as_str()
            .unwrap();
        assert!(
            proposal["result"]["structuredContent"]
                .get("root")
                .is_none()
        );
        let args = json!({"artifact_handle":handle,"action":"export_lake","idempotency_key":"snapshot-export","approval_ticket":true});
        let r = client.tool(10, "onto_invoke_action", args.clone()).await;
        let id = r["ticket"]["id"].as_str().unwrap().to_owned();
        assert_eq!(r["status"], "hitl_approval_required");
        assert_eq!(r["ticket"]["valid_at_ns"], Value::Null);
        assert_eq!(client.tool(11, "onto_invoke_action", args.clone()).await, r);
        let mut forged = args.clone();
        forged["approval_ticket"] = json!(id);
        let denied = client.call(tool(12, "onto_invoke_action", forged)).await;
        assert!(denied["result"]["isError"] == true || denied.get("error").is_some());
        let mut changed = args.clone();
        changed["idempotency_key"] = json!("different");
        assert!(
            service
                .call(
                    &external(),
                    "onto_invoke_action",
                    changed,
                    &CallCancel::default()
                )
                .await
                .is_err()
        );
        let mut low = external();
        low.principal = "visitor".into();
        assert!(
            service
                .call(&low, "onto_invoke_action", args, &CallCancel::default())
                .await
                .is_err()
        );
        let forged = request(13, "ontobase/approve", json!({"ticket":id}));
        if let Client::Http(addr) = &client {
            let response = raw_http(*addr, &forged, SECRET, &format!("http://{addr}")).await;
            assert!(response.starts_with("HTTP/1.1 404"));
            assert!(response.contains("-32601"));
        } else {
            assert_eq!(client.call(forged).await["error"]["code"], -32601);
        }
        assert!(db.host().inspect_lake(&ctx).await.is_err());
        let foreign = ApprovalAuthority::default().attest(id.clone().into(), officer.clone());
        assert!(matches!(
            service.resume_archive_approved(&foreign, &ctrl).await,
            Err(Error::PermissionDenied)
        ));
        let own = service
            .archive_approval_authority()
            .attest(id.clone().into(), ctx.clone());
        assert!(matches!(
            service.resume_archive_approved(&own, &ctrl).await,
            Err(Error::PermissionDenied)
        ));
        if let Some(prev) = &saved {
            assert_eq!(prev, &id);
        }
        saved = Some(id);
    }
    let trusted = service
        .archive_approval_authority()
        .attest(saved.unwrap().into(), officer.clone());
    let cancelled = ActionControl::new(Duration::from_secs(60));
    cancelled.cancel();
    assert!(
        service
            .resume_archive_approved(&trusted, &cancelled)
            .await
            .is_err()
    );
    assert!(db.host().inspect_lake(&ctx).await.is_err());
    let (first, second) = futures_util::future::join(
        service.resume_archive_approved(&trusted, &ctrl),
        service.resume_archive_approved(&trusted, &ctrl),
    )
    .await;
    let first = first.unwrap();
    assert_eq!(second.unwrap(), first);
    assert!(first["root"].is_string());
    assert_eq!(
        db.host().inspect_lake(&ctx).await.unwrap().source.head,
        epoch
    );
    let delayed = Arc::new(DecisionService::new(db.host()).with_archive_branch(branch));
    let mut client = Client::with_service(delayed.clone(), false).await;
    let prepared = client.call(request_op(json!({"op":"export_lake"}))).await;
    let proposal=client.tool(21,"onto_invoke_action",json!({"artifact_handle":prepared["result"]["structuredContent"]["artifact_handle"],"action":"export_lake","idempotency_key":"delayed","approval_ticket":true})).await;
    let delayed_ticket = delayed
        .archive_approval_authority()
        .attest(proposal["ticket"]["id"].as_str().unwrap().into(), officer);
    let next_head = db
        .write(
            WriteBatch {
                changes: vec![fact(
                    1,
                    1,
                    2,
                    EncodedValue::node(node(2)),
                    TrustTier::UserDirect,
                )],
                ..Default::default()
            },
            Default::default(),
            Some(epoch),
        )
        .await
        .unwrap();
    assert!(next_head > epoch);
    assert!(matches!(
        delayed
            .resume_archive_approved(&delayed_ticket, &ctrl)
            .await,
        Err(Error::Fenced)
    ));
    assert_eq!(
        service
            .resume_archive_approved(&trusted, &ctrl)
            .await
            .unwrap(),
        first
    );
    println!(
        "archive management 2 transports; public/foreign/low-right approval=0 publications; concurrent trusted replay=1 original receipt"
    );
}
#[test]
fn archive_restore_stages_without_publishing_and_needs_trusted_restorer() {
    run_admin(archive_restore_stages_without_publishing_and_needs_trusted_restorer_body());
}
async fn archive_restore_stages_without_publishing_and_needs_trusted_restorer_body() {
    let input = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let src = Embedded::open(input.path(), TENANT, "main").await.unwrap();
    let dst = Embedded::open(output.path(), TENANT, "main").await.unwrap();
    let head = src.define_schema(&model(), SchemaEpoch(0)).await.unwrap();
    src.wait(head, Duration::from_secs(15)).await.unwrap();
    let s = src.host();
    let d = dst.host();
    let from = s.catalog().branch_version(src.branch()).await.unwrap();
    let empty = d.catalog().branch_version(dst.branch()).await.unwrap();
    let limits = BundleLimits {
        max_objects: 4096,
        max_bytes: 16 << 30,
        max_chunk_bytes: 256 << 10,
    };
    let manifest = s.storage().export_bundle(&from, limits).await.unwrap();
    let ss = Arc::new(DecisionService::new(s).with_archive_branch(src.branch().clone()));
    let ds = Arc::new(DecisionService::new(d.clone()).with_archive_branch(dst.branch().clone()));
    let mut reader = Client::with_service(ss, false).await;
    let mut writer = Client::with_service(ds.clone(), true).await;
    let msg = |commit: CommitEpoch, op: Value| {
        request(
            1,
            "ontobase/archive",
            json!({"commit":commit.0.to_string(),"operation":op}),
        )
    };
    let raw = reader.call(msg(head, json!({"op":"export_bundle"}))).await;
    let export = &raw["result"]["structuredContent"];
    let raw = writer
        .call(msg(
            empty.head,
            json!({"op":"begin_import","root":export["root"]}),
        ))
        .await;
    let stage = raw["result"]["structuredContent"]["handle"]
        .as_str()
        .unwrap();
    for object in &manifest.objects {
        let id = blake3::Hash::from_bytes(object.digest).to_hex().to_string();
        let mut off = 0;
        while off < object.length {
            let n = (object.length - off).min(u64::from(limits.max_chunk_bytes));
            let raw=reader.call(msg(head,json!({"op":"read_chunk","handle":export["handle"],"object":id,"offset":off,"length":n}))).await;
            let data = raw["result"]["structuredContent"]["data"].as_str().unwrap();
            let staged = writer
                .call(msg(
                    empty.head,
                    json!({"op":"stage_chunk","handle":stage,"object":id,"offset":off,"data":data}),
                ))
                .await;
            assert!(
                staged["result"]["structuredContent"].is_object(),
                "{staged}"
            );
            off += n;
        }
    }
    let prepared = writer
        .call(msg(
            empty.head,
            json!({"op":"import_bundle","handle":stage,"key":"approved-restore"}),
        ))
        .await;
    let handle = prepared["result"]["structuredContent"]["artifact_handle"]
        .as_str()
        .unwrap();
    let bound = json!({"artifact_handle":handle,"action":"import_bundle","idempotency_key":"approved-restore","approval_ticket":true});
    let mut wrong = bound.clone();
    wrong["idempotency_key"] = json!("substituted");
    assert!(
        ds.call(
            &external(),
            "onto_invoke_action",
            wrong,
            &CallCancel::default()
        )
        .await
        .is_err()
    );
    let gated = writer.tool(4, "onto_invoke_action", bound).await;
    let id = gated["ticket"]["id"].as_str().unwrap();
    assert_eq!(
        d.catalog().branch_version(dst.branch()).await.unwrap(),
        empty
    );
    let officer = dst
        .context("approval-officer", "records", Some(empty.head), None)
        .await
        .unwrap();
    let trusted = ds.archive_approval_authority().attest(id.into(), officer);
    let ctl = ActionControl::new(Duration::from_secs(60));
    let receipt = ds.resume_archive_approved(&trusted, &ctl).await.unwrap();
    assert_eq!(
        ds.resume_archive_approved(&trusted, &ctl).await.unwrap(),
        receipt
    );
    assert_eq!(
        receipt["root"],
        blake3::Hash::from_bytes(manifest.root).to_hex().as_str()
    );
    assert_eq!(
        d.catalog().branch_version(dst.branch()).await.unwrap().head,
        head
    );
    println!(
        "restore approval source objects={} pristine destination until host recovery; original receipt after source-head change",
        manifest.objects.len()
    );
}
#[test]
fn archive_revoked_requester_cannot_use_an_approved_ticket_on_the_replacement_stack() {
    run_admin(revoked_requester());
}
async fn revoked_requester() {
    let branch = BranchName {
        tenant: TENANT,
        name: "main".into(),
    };
    let mem = Arc::new(memory::Memory::new(branch.clone(), &model()));
    let stack = seed::<true>(mem.clone(), mem, branch.clone(), false).await;
    let version = stack.host.catalog().branch_version(&branch).await.unwrap();
    let service = Arc::new(DecisionService::new(stack.host).with_archive_branch(branch.clone()));
    let mut c = Client::with_service(service.clone(), false).await;
    let request = request(
        9,
        "ontobase/archive",
        json!({"commit":version.head.0.to_string(),"operation":{"op":"export_lake"}}),
    );
    let handle =
        c.call(request.clone()).await["result"]["structuredContent"]["artifact_handle"].clone();
    let ticket=c.tool(10,"onto_invoke_action",json!({"artifact_handle":handle,"action":"export_lake","idempotency_key":"revoked","approval_ticket":true})).await;
    let officer = AuthContext {
        snapshot: SnapshotView {
            branch,
            commit: version.head,
            valid_at: None,
        },
        principal: "approval-officer".into(),
        namespace: "records".into(),
        policy_tags: Default::default(),
    };
    let approval = service
        .archive_approval_authority()
        .attest(ticket["ticket"]["id"].as_str().unwrap().into(), officer);
    stack.pause.archive_revoked.store(true, Ordering::SeqCst);
    assert!(matches!(
        service
            .resume_archive_approved(&approval, &ActionControl::new(Duration::from_secs(5)))
            .await,
        Err(Error::PermissionDenied)
    ));
    assert_eq!(c.call(request).await["result"]["isError"], true);
}
