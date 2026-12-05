use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ontobase_cli_sdk::archive::{Archives, Operation, lake_files};
use std::time::Duration;

#[test]
fn lake_only_delivery_without_backup_rights() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(deliver());
}

async fn deliver() {
    let from = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let db = Embedded::open(from.path(), TenantId(1), "main")
        .await
        .unwrap();
    let mut model = OntologyDefinition::new(1, 1);
    for id in 1..=2 {
        model.tbox.predicates.insert(
            id,
            Property {
                name: format!("p{id}"),
                datatype: Datatype::Node,
                domain: None,
                range: None,
            },
        );
    }
    db.define_schema(&model, SchemaEpoch(0)).await.unwrap();
    let host = db.host();
    let control = ActionControl::new(Duration::from_secs(60));
    let sessions = Archives::default();
    let mut last = None;
    for id in 1..=3 {
        let mut changes = vec![fact(id, false, 10)];
        if id == 1 {
            changes.push(fact(77, true, 10));
        }
        db.write(
            WriteBatch {
                changes,
                properties: vec![],
            },
            Default::default(),
            None,
        )
        .await
        .unwrap();
        let mut ctx = db.context("lake-reader", "ns", None, None).await.unwrap();
        ctx.policy_tags.insert("lake-export".into());
        assert!(matches!(
            sessions
                .run(&host, &ctx, Operation::ExportBundle {}, &control)
                .await,
            Err(Error::PermissionDenied)
        ));
        let version = host
            .catalog()
            .branch_version(&ctx.snapshot.branch)
            .await
            .unwrap();
        let stale = BranchVersion {
            generation: version.generation + 1,
            ..version.clone()
        };
        assert!(matches!(
            host.export_lake_bound(&ctx, &stale, Default::default(), &control)
                .await,
            Err(Error::Fenced)
        ));
        host.export_lake_bound(&ctx, &version, Default::default(), &control)
            .await
            .unwrap();
        last = Some(ctx);
    }
    let ctx = last.unwrap();
    let issued = sessions
        .run(&host, &ctx, Operation::OpenLakeFiles {}, &control)
        .await
        .unwrap();
    let files = issued["files"].as_array().unwrap();
    assert!(
        files
            .iter()
            .all(|v| !v["name"].as_str().unwrap().contains(':'))
    );
    let f = files
        .iter()
        .find(|f| f["name"] == "alignment.json")
        .unwrap();
    let handle = issued["handle"].as_str().unwrap();
    let req = || Operation::ReadChunk {
        handle: handle.into(),
        object: f["object"].as_str().unwrap().into(),
        offset: 0,
        length: f["length"].as_str().unwrap().parse().unwrap(),
    };
    let mut wrong = ctx.clone();
    wrong.principal = "other".into();
    assert!(matches!(
        sessions.run(&host, &wrong, req(), &control).await,
        Err(Error::PermissionDenied)
    ));
    let result = sessions.run(&host, &ctx, req(), &control).await.unwrap();
    let bytes = URL_SAFE_NO_PAD
        .decode(result["data"].as_str().unwrap())
        .unwrap();
    assert_eq!(blake3::hash(&bytes).to_hex().as_str(), f["object"]);
    assert!(
        std::str::from_utf8(&bytes)
            .unwrap()
            .contains("file:///ontobase-lake/")
    );
    sessions
        .run(
            &host,
            &ctx,
            Operation::Close {
                handle: handle.into(),
            },
            &control,
        )
        .await
        .unwrap();
    assert!(matches!(
        sessions.run(&host, &ctx, req(), &control).await,
        Err(Error::PermissionDenied)
    ));
    let dest = std::env::var_os("ONTOBASE_TEST_DELIVERED_LAKE_OUTPUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| out.path().join("tables"));
    let result = lake_files::export(&host, &ctx, &dest, &control)
        .await
        .unwrap();
    assert_eq!(result["files"].as_u64().unwrap(), files.len() as u64);
    drop(host);
    drop(db);
    from.close().unwrap();
    assert!(dest.join("alignment.json").exists());
    println!(
        "lake_file_delivery=1 backup_permission_denied=3 stale_generation_rejections=3 scoped_handle_checks=3 source_removed=true files={} bytes={}",
        files.len(),
        result["bytes"]
    );
}
