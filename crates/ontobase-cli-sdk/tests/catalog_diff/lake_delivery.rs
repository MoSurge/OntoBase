use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ontobase_cli_sdk::archive::{Archives, Operation, lake_files};
use std::time::Duration;

#[test]
fn declared_types_only_promote_at_threshold_or_with_an_authorized_core_declaration() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(shred());
}

async fn shred() {
    let dir = tempfile::tempdir().unwrap();
    let db = Embedded::open(dir.path(), TenantId(1), "main")
        .await
        .unwrap();
    let mut model = OntologyDefinition::new(1, 1);
    for pred in 1..=7 {
        model.tbox.predicates.insert(
            pred,
            Property {
                name: format!("p{pred}"),
                datatype: Datatype::Node,
                domain: None,
                range: None,
            },
        );
    }
    model.tbox.core_predicates = [5, 6, 7, 8].into();
    assert!(model.compile(Default::default()).is_err());
    model.tbox.core_predicates.remove(&8);
    db.define_schema(&model, SchemaEpoch(0)).await.unwrap();
    let mut changes = Vec::new();
    for subject in 1..=100 {
        for (pred, n) in [(2u32, 100), (3, 4), (4, 5), (5, 1), (7, 1)] {
            if subject <= n {
                let mut row = fact(u64::from(pred) * 100 + subject, pred == 7, 10);
                row.fact.subject = NodeId::Entity(EntityId::new(1, subject).unwrap());
                row.fact.predicate = PredId::new(pred);
                changes.push(row);
            }
        }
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
    let host = db.host();
    for schema_access in [false, true] {
        let mut ctx = db.context("export-reader", "ns", None, None).await.unwrap();
        ctx.policy_tags.insert("lake-export".into());
        if schema_access {
            ctx.policy_tags.insert("schema-reader".into());
        }
        host.export_lake(&ctx, Default::default()).await.unwrap();
        let limit = BundleLimits {
            max_objects: 512,
            max_bytes: 16 << 20,
            max_chunk_bytes: 1 << 20,
        };
        let pin = host
            .open_lake_files(&ctx, LakeLayout::Portable, limit)
            .await
            .unwrap();
        let f = pin
            .files()
            .iter()
            .find(|f| f.name == "archive.json")
            .unwrap();
        let bytes = host
            .read_lake_chunk(&ctx, &pin, f.digest, 0, u32::try_from(f.length).unwrap())
            .await
            .unwrap();
        let index: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let t = &index["tables"][0][0];
        assert_eq!(t["rows"], 100);
        let fields = t["schema"]["fields"].as_array().unwrap();
        let has = |p: u32| fields.iter().any(|f| f["name"] == format!("p_{p:08x}"));
        assert!(has(2) && !has(3) && has(4) && has(5));
        assert_eq!(has(6), schema_access);
        assert_eq!(has(7), schema_access);
        assert!(index["registry"]["3"].is_number());
        assert_eq!(index["registry"]["7"].is_number(), schema_access);
        assert_eq!(index["tables"][1][0]["rows"], 110);
    }
    println!(
        "shred_domains=2 rows_per_domain=100 visible_stated=110 coverage=4,5 sparse_core=1 all_null_core=0 hidden_facts_exported=0"
    );
}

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
