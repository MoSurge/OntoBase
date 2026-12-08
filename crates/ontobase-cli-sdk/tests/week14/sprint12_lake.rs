use super::sprint11::{Fixture, Stack};
use super::*;
use std::path::Path;

fn interval(a: i64, b: Option<i64>) -> ValidInterval {
    ValidInterval::new(TimestampNs(a), b.map(TimestampNs)).unwrap()
}

async fn advance(f: &mut Fixture, changes: Vec<FactChange>) {
    let result =
        f.db.apply_and_entail(
            WriteBatch {
                changes,
                properties: vec![],
            },
            WriteOptions {
                branch: f.version.branch.clone(),
                expected_head: Some(f.version.head),
            },
        )
        .await
        .unwrap();
    result.entailment.unwrap();
    f.version =
        f.db.catalog()
            .branch_version(&f.version.branch)
            .await
            .unwrap();
    f.ctx.snapshot.commit = f.version.head;
}

pub(super) async fn write_three(path: &Path, hidden: bool) -> ([LakePublication; 3], Fixture) {
    let mut f = Fixture::open(Stack::Local, path).await;
    f.ctx.snapshot.valid_at = None;
    f.ctx.policy_tags.insert("archive-reader".into());
    let mut a = fact(10, 1, 7, EncodedValue::node(n(8)), TrustTier::UserDirect);
    a.fact.valid = interval(0, None);
    advance(&mut f, vec![a.clone()]).await;
    let e1 = f.db.export_lake(&f.ctx, Default::default()).await.unwrap();
    a.fact.valid = interval(0, Some(5));
    let mut later = a.clone();
    later.fact.handle.id = FactId::new(TENANT.0, 11).unwrap();
    later.fact.valid = interval(8, None);
    let mut passage = fact(
        12,
        2,
        TEXT,
        EncodedValue::inline_text("lake").unwrap(),
        TrustTier::ExternalUntrusted,
    );
    passage.fact.valid = interval(0, None);
    let mut edits = vec![a, later.clone(), passage];
    if hidden {
        let mut extra = fact(
            13,
            1,
            7,
            EncodedValue::node(n(8)),
            TrustTier::SystemVerified,
        );
        extra.fact.valid = interval(2, Some(4));
        extra.fact.handle.policy_tags = Arc::new(["secret".into()].into());
        let mut decoy = fact(
            14,
            3,
            TEXT,
            EncodedValue::inline_text("SECRET").unwrap(),
            TrustTier::ExternalUntrusted,
        );
        decoy.fact.handle.policy_tags = extra.fact.handle.policy_tags.clone();
        edits.extend([extra, decoy]);
    }
    advance(&mut f, edits).await;
    let (a, b) = futures_util::join!(
        f.db.export_lake(&f.ctx, Default::default()),
        f.db.export_lake(&f.ctx, Default::default())
    );
    let e2 = a.unwrap();
    assert_eq!(e2, b.unwrap());
    if hidden {
        let mut priv_ctx = f.ctx.clone();
        priv_ctx.policy_tags.insert("secret".into());
        let high =
            f.db.export_lake(&priv_ctx, Default::default())
                .await
                .unwrap();
        assert_ne!(e2.root, high.root);
        assert_eq!(e2, f.db.inspect_lake(&f.ctx).await.unwrap());
    }
    later.kind = ChangeKind::Retract;
    advance(&mut f, vec![later]).await;
    let e3 = f.db.export_lake(&f.ctx, Default::default()).await.unwrap();
    let mut old = f.ctx.clone();
    old.snapshot.commit = e1.source.head;
    assert_eq!(e1, f.db.inspect_lake(&old).await.unwrap());
    ([e1, e2, e3], f)
}

#[test]
fn sprint12_lake_three_snapshots_and_auth_domains() {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(panel());
}
async fn panel() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = std::env::var_os("ONTOBASE_TEST_LAKE_OUTPUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| temp.path().join("source"));
    let (a, mut fixture) = write_three(&db_path, true).await;
    let (b, _) = write_three(&temp.path().join("control"), false).await;
    for (x, y) in a.iter().zip(&b) {
        let xroot = db_path
            .join("lake")
            .join(blake3::Hash::from_bytes(x.root).to_hex().as_str())
            .join("standard");
        let yroot = temp
            .path()
            .join("control/lake")
            .join(blake3::Hash::from_bytes(y.root).to_hex().as_str())
            .join("standard");
        let canonical_directory = |dir: &Path| {
            let bytes = std::fs::read(dir.join("archive.json")).unwrap();
            let mut descriptor: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            for history in descriptor["tables"].as_array_mut().unwrap() {
                for generation in history.as_array_mut().unwrap() {
                    generation.as_object_mut().unwrap().remove("time");
                }
            }
            descriptor
        };
        assert_eq!(canonical_directory(&xroot), canonical_directory(&yroot));
        for table in ["objects_shredded", "facts_stated", "facts_inferred"] {
            for ent in std::fs::read_dir(xroot.join(table).join("data")).unwrap() {
                let ent = ent.unwrap();
                assert_eq!(
                    std::fs::read(ent.path()).unwrap(),
                    std::fs::read(yroot.join(table).join("data").join(ent.file_name())).unwrap()
                );
            }
            for ent in std::fs::read_dir(xroot.join(table).join("metadata")).unwrap() {
                let ent = ent.unwrap();
                if ent.path().extension().is_some_and(|s| s == "puffin") {
                    assert_eq!(
                        std::fs::read(ent.path()).unwrap(),
                        std::fs::read(yroot.join(table).join("metadata").join(ent.file_name()))
                            .unwrap()
                    );
                }
            }
        }
        println!(
            "source_epoch={} table_snapshots={},{},{} root={}",
            x.source.head.0,
            x.snapshots.objects,
            x.snapshots.stated_facts,
            x.snapshots.inferred_facts,
            blake3::Hash::from_bytes(x.root).to_hex()
        );
    }
    let mut denied = fixture.ctx.clone();
    denied.policy_tags.clear();
    assert!(matches!(
        fixture.db.inspect_lake(&denied).await,
        Err(Error::PermissionDenied)
    ));
    let limits = BundleLimits {
        max_objects: 1024,
        max_bytes: 32 << 20,
        max_chunk_bytes: 1024,
    };
    let stale = BranchVersion {
        generation: fixture.version.generation + 1,
        ..fixture.version.clone()
    };
    assert!(matches!(
        fixture.db.catalog().inspect_lake(&stale, [0; 32]).await,
        Err(Error::Fenced)
    ));
    assert!(matches!(
        fixture
            .db
            .catalog()
            .open_lake_files(&stale, [0; 32], LakeLayout::Portable, limits)
            .await,
        Err(Error::Fenced)
    ));
    let mut limited = fixture.ctx.clone();
    limited.principal = "expires-after-four".into();
    assert_eq!(limited.snapshot.commit.0, 4);
    fixture
        .db
        .export_lake(&limited, Default::default())
        .await
        .unwrap();
    let pin = fixture
        .db
        .open_lake_files(&limited, LakeLayout::Portable, limits)
        .await
        .unwrap();
    let file = pin
        .files()
        .iter()
        .find(|f| f.name == "alignment.json")
        .unwrap();
    let next = fact(21, 8, 7, EncodedValue::node(n(9)), TrustTier::UserDirect);
    advance(&mut fixture, vec![next]).await;
    assert!(matches!(
        fixture.db.inspect_lake(&limited).await,
        Err(Error::PermissionDenied)
    ));
    assert!(matches!(
        fixture
            .db
            .read_lake_chunk(&limited, &pin, file.digest, 0, 1)
            .await,
        Err(Error::PermissionDenied)
    ));
    println!("stale_generation_reads_denied=2 revoked_historic_inspect_or_chunk_denied=2");
    let mut alt = Fixture::open(Stack::Memory, &temp.path().join("mem")).await;
    alt.ctx.snapshot.valid_at = None;
    alt.ctx.policy_tags.insert("archive-reader".into());
    assert!(matches!(
        alt.db.inspect_lake(&alt.ctx).await,
        Err(Error::Unsupported { .. })
    ));
}
