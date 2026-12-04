mod common;

use common::TestDir;
use futures_executor::block_on;
use ontobase_id::EntityId;
use ontobase_segment::{SegmentReader, vector::v3::SlotIndex};
use ontobase_storage_local::LocalStorage;
use ontobase_traits::{media_v2 as media, *};
use std::sync::Arc;

const TENANT: TenantId = TenantId(23);
const PRED: PredId = PredId::new(70);

fn row(
    model: u32,
    id: u64,
    format: media::FieldFormat,
    value: Option<media::FieldValue>,
) -> media::FieldChange {
    let subject = NodeId::Entity(EntityId::new(TENANT.0, 1).unwrap());
    media::FieldChange {
        fact: FactRecord {
            handle: FactHandle {
                tenant: TENANT,
                id: FactId::new(TENANT.0, id).unwrap(),
                kind: FactKind::Stated,
                trust: TrustTier::ExternalUntrusted,
                namespace: "docs".into(),
                policy_tags: Arc::new(PolicyTagSet::from(["reader".into()])),
            },
            subject,
            predicate: PRED,
            object: EncodedValue::node(subject),
            valid: ValidInterval::new(TimestampNs(-2), None).unwrap(),
            confidence: Confidence::from_bits(0x3c00).unwrap(),
            props_ref: None,
        },
        model_id: model,
        format,
        value,
    }
}
async fn write(
    db: &LocalStorage,
    branch: &BranchName,
    fields: Vec<media::FieldChange>,
) -> Result<CommitEpoch> {
    db.apply_multimodal_v2(
        WriteBatch::default(),
        media::MediaBatch {
            fields,
            ..Default::default()
        },
        WriteOptions {
            branch: branch.clone(),
            expected_head: None,
        },
    )
    .await
}
fn view(branch: &BranchName, commit: CommitEpoch) -> SnapshotView {
    SnapshotView {
        branch: branch.clone(),
        commit,
        valid_at: None,
    }
}
fn format_version(path: &std::path::Path) -> Vec<u8> {
    let db = fjall::Database::builder(path).open().unwrap();
    let settings = db
        .keyspace("settings", fjall::KeyspaceCreateOptions::default)
        .unwrap();
    settings.get("format-pos").unwrap().unwrap().to_vec()
}
async fn sealed_rows(db: &LocalStorage, state: &SemanticSnapshot) -> Vec<media::FieldChange> {
    let mut out = Vec::new();
    for &id in state.segments.iter() {
        let segment = db.open_segment(id).await.unwrap();
        let reader = SegmentReader::open(&segment).unwrap();
        let idx = SlotIndex::open(&reader).unwrap().unwrap();
        for slot in idx.fields() {
            for i in 0..slot.rows() {
                out.push(slot.row(i as u32).unwrap())
            }
        }
    }
    out
}
#[test]
fn extended_media_atomic_upgrade_fork_and_precise_slot_retraction() {
    block_on(async {
        let dir = TestDir::new();
        let db = LocalStorage::open(&dir.path, [PRED]).unwrap();
        let main = db.ensure_main(TENANT).unwrap();
        let dense = media::FieldFormat::Dense {
            dim: 3,
            bit_width: 4,
            metric: media::VectorMetric::SquaredL2,
        };
        let old = row(
            1,
            11,
            dense,
            Some(media::FieldValue::Dense([1., 2., 3.].into())),
        );
        write(&db, &main, vec![old.clone()]).await.unwrap();
        let legacy = db
            .compact(&main, Default::default())
            .await
            .unwrap()
            .snapshot;
        let old_id = legacy.segments[0];
        let old_file = db.open_segment(old_id).await.unwrap();
        assert_eq!(
            SegmentReader::open(&old_file)
                .unwrap()
                .header()
                .capabilities,
            7
        );
        let mrl = media::FieldFormat::Matryoshka {
            dim: 3,
            prefix_dim: 2,
            bit_width: 9,
            metric: media::VectorMetric::Cosine,
        };
        let binary = media::FieldFormat::Binary {
            bits: 65,
            metric: media::VectorMetric::Tanimoto,
        };
        let multi = media::FieldFormat::MultiVector {
            token_dim: 3,
            metric: media::VectorMetric::InnerProduct,
        };
        let prefix_zero = row(
            2,
            12,
            mrl,
            Some(media::FieldValue::Dense([0., 0., 2.].into())),
        );
        assert!(write(&db, &main, vec![prefix_zero]).await.is_err());
        assert_eq!(
            db.read_manifest(&main, None).await.unwrap().commit,
            legacy.commit
        );
        drop(db);
        assert_eq!(format_version(&dir.path), [1, 0, 0, 0, 70]);
        let db = LocalStorage::open(&dir.path, [PRED]).unwrap();
        let d = row(
            2,
            12,
            mrl,
            Some(media::FieldValue::Dense([1., 0., 2.].into())),
        );
        let b = row(
            2,
            13,
            binary,
            Some(media::FieldValue::Binary(
                [3u64.to_be_bytes(), 1u64.to_be_bytes()].concat().into(),
            )),
        );
        let m = row(
            2,
            14,
            multi,
            Some(media::FieldValue::MultiVector(
                vec![Arc::from([0., 0., 0.])].into(),
            )),
        );
        let epoch = write(&db, &main, vec![d.clone(), b.clone(), m.clone()])
            .await
            .unwrap();
        let definition = db
            .media_slot_definition(&view(&main, epoch), PRED, 2, media::Modality::MultiVector)
            .await
            .unwrap()
            .unwrap();
        let spec = ontobase_segment::vector::v3::SlotSpec::from_definition(&definition).unwrap();
        assert_eq!(spec.format, multi);
        assert!(
            db.media_slot_definition(
                &view(&main, legacy.commit),
                PRED,
                2,
                media::Modality::MultiVector
            )
            .await
            .unwrap()
            .is_none()
        );
        let head_before = db.read_manifest(&main, None).await.unwrap().commit;
        // Reinterpreting an existing legacy F or a registered MRL G must abort the graph+media batch.
        assert!(
            write(&db, &main, vec![row(1, 16, mrl, d.value.clone())])
                .await
                .is_err()
        );
        assert!(
            write(&db, &main, vec![row(2, 17, dense, old.value.clone())])
                .await
                .is_err()
        );
        assert_eq!(
            db.read_manifest(&main, None).await.unwrap().commit,
            head_before
        );
        drop(db);
        assert_eq!(format_version(&dir.path), [2, 0, 0, 0, 70]);
        let db = LocalStorage::open(&dir.path, [PRED]).unwrap();
        let delta = db
            .media_delta_v2(&view(&main, epoch), legacy.commit)
            .await
            .unwrap();
        assert_eq!(delta.fields.len(), 3);
        assert!(
            delta
                .fields
                .iter()
                .all(|f| f.fact.handle.trust == TrustTier::ExternalUntrusted)
        );
        for expected in [&d, &b, &m] {
            assert!(delta.fields.iter().any(
                |row| row.scoped_key() == expected.scoped_key() && row.value == expected.value
            ));
        }
        let scans_before = db.full_spo_scans();
        let compacted = db
            .compact(&main, Default::default())
            .await
            .unwrap()
            .snapshot;
        assert_eq!(db.full_spo_scans(), scans_before);
        let all = sealed_rows(&db, &compacted).await;
        assert_eq!(all.len(), 4);
        for expected in [&old, &d, &b, &m] {
            assert!(all.iter().any(
                |row| row.scoped_key() == expected.scoped_key() && row.value == expected.value
            ));
        }
        let fork = BranchName {
            tenant: TENANT,
            name: "fork".into(),
        };
        db.create_branch(&main, &fork).await.unwrap();
        let retract = media::FieldChange {
            value: None,
            ..d.clone()
        };
        write(&db, &fork, vec![retract]).await.unwrap();
        let scans_before = db.full_spo_scans();
        let fork_state = db
            .compact(&fork, Default::default())
            .await
            .unwrap()
            .snapshot;
        assert_eq!(db.full_spo_scans(), scans_before);
        drop(db);
        let db = LocalStorage::open(&dir.path, [PRED]).unwrap();
        let surviving = sealed_rows(&db, &fork_state).await;
        assert_eq!(surviving.len(), 3);
        assert!(
            !surviving
                .iter()
                .any(|row| row.scoped_key() == d.scoped_key())
        );
        for expected in [&old, &b, &m] {
            assert!(
                surviving
                    .iter()
                    .any(|row| row.scoped_key() == expected.scoped_key())
            );
        }
        assert_eq!(sealed_rows(&db, &compacted).await.len(), 4);
        assert_eq!(
            db.read_manifest(&main, Some(legacy.commit))
                .await
                .unwrap()
                .segments
                .as_ref(),
            &[old_id]
        );
        let republished = ontobase_segment::graph::seal_graph(
            &db,
            &db,
            &fork,
            CommitEpoch(fork_state.commit.0 + 1),
            16,
            &[],
            ontobase_segment::graph::GraphBudget {
                max_edges: 32,
                max_nodes: 16,
                max_segments: 8,
            },
        )
        .await
        .unwrap();
        assert_eq!(sealed_rows(&db, &republished).await.len(), 3);
    })
}

/// Set this to an archived v0.1/Sprint 9 CLI. Test both sides of the on-disk
/// gate with the same POS definition, tenant, branch, executable and command.
#[test]
#[ignore = "release interop with an archived v0.1 reader; set ONTOBASE_LEGACY_CLI"]
fn prior_release_accepts_old_database_and_refuses_upgraded_database() {
    use std::process::{Command, Stdio};
    let legacy = std::env::var_os("ONTOBASE_LEGACY_CLI").unwrap();
    let dir = TestDir::new();
    let run = || {
        Command::new(&legacy)
            .arg("--db")
            .arg(&dir.path)
            .args(["--tenant", "23", "serve"])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let accepted = run();
    assert!(
        accepted.status.success(),
        "{}",
        String::from_utf8_lossy(&accepted.stderr)
    );
    let db = LocalStorage::open(&dir.path, []).unwrap();
    let main = db.ensure_main(TENANT).unwrap();
    let value = media::FieldValue::Binary(3u64.to_be_bytes().as_slice().into());
    let fmt = media::FieldFormat::Binary {
        bits: 5,
        metric: media::VectorMetric::Hamming,
    };
    let epoch = block_on(write(&db, &main, vec![row(2, 18, fmt, Some(value))])).unwrap();
    drop(db);
    let refused = run();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains("configuration differs from the durable index definition")
    );
    let db = LocalStorage::open(&dir.path, []).unwrap();
    assert_eq!(
        block_on(db.read_manifest(&main, None)).unwrap().commit,
        epoch
    );
    println!(
        "frozen CLI before upgrade={} after upgrade={} current reader at epoch={}",
        accepted.status, refused.status, epoch.0
    );
}

#[test]
fn imported_projection_survives_hot_writes_fork_and_reseal() {
    use ontobase_segment::{encode_segment, search_fields_v2, vector::v3::SlotSpec};
    let multi = media::FieldFormat::MultiVector {
        token_dim: 3,
        metric: media::VectorMetric::InnerProduct,
    };
    let tokens = media::FieldValue::MultiVector(vec![Arc::from([0.5, 0., -2.])].into());
    let updated_tokens = media::FieldValue::MultiVector(
        vec![Arc::from([1., 0., 0.]), Arc::from([0., 1., 0.])].into(),
    );
    let cases = [
        // First f32 SimHash coefficient after the definition prefix and FDE header.
        (multi, tokens.clone(), updated_tokens.clone(), Some(28 + 64)),
        (multi, tokens, updated_tokens, None),
        // A legacy-shaped dense slot may have a non-default rotation seed.
        (
            media::FieldFormat::Dense {
                dim: 3,
                bit_width: 4,
                metric: media::VectorMetric::SquaredL2,
            },
            media::FieldValue::Dense([0.5, 0., -2.].into()),
            media::FieldValue::Dense([1., 0., 0.].into()),
            Some(20),
        ),
    ];
    for (format, raw, updated, offset) in cases {
        block_on(async {
            let dir = TestDir::new();
            let db = LocalStorage::open(&dir.path, []).unwrap();
            let main = db.ensure_main(TENANT).unwrap();
            let field = row(5, 99, format, Some(raw));
            let base = SlotSpec::new(PRED, 5, format, None).unwrap();
            let bytes = match offset {
                Some(offset) => {
                    let mut custom = base.canonical_definition();
                    custom[offset] ^= 0x80;
                    custom
                }
                // Original revision-one definition exported by the a5f1b0c encoder.
                None => include_bytes!("fixtures/a5f1b0c-muvera-v1.bin").to_vec(),
            };
            let imported = SlotSpec::from_definition(&bytes).unwrap();
            assert_ne!(imported.digest(), base.digest());
            if offset.is_none() {
                assert_eq!(imported.rerank_limit(10_000), 128);
                assert_eq!(imported.index_dim, 4096);
            }
            let graph = encode_segment(TENANT, &[(field.fact.subject, true)], &[]).unwrap();
            let specs = [((PRED, 5, format.modality()), imported.clone())]
                .into_iter()
                .collect();
            let file = search_fields_v2::seal(graph, std::slice::from_ref(&field), &specs).unwrap();
            db.import_segment(&file).await.unwrap();
            let mut next = db.read_manifest(&main, None).await.unwrap();
            let before = next.commit;
            next.commit = CommitEpoch(before.0 + 1);
            next.segments = Arc::from([file.id]);
            let published = db
                .commit_manifest(ManifestDelta {
                    expected_head: before,
                    next,
                })
                .await
                .unwrap();
            let fork = BranchName {
                tenant: TENANT,
                name: "draft".into(),
            };
            db.create_branch(&main, &fork).await.unwrap();
            drop(db);
            let db = LocalStorage::open(&dir.path, []).unwrap();
            let mut changed = field.clone();
            changed.value = Some(updated);
            let hot = write(&db, &fork, vec![changed.clone()]).await.unwrap();
            let stored = db
                .media_slot_definition(&view(&fork, hot), PRED, 5, format.modality())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(stored.as_ref(), bytes);
            let delta = db
                .media_delta_v2(&view(&fork, hot), published.commit)
                .await
                .unwrap();
            assert_eq!(delta.fields[0].value, changed.value);
            let packed = db
                .compact(&fork, Default::default())
                .await
                .unwrap()
                .snapshot;
            let file = db.open_segment(packed.segments[0]).await.unwrap();
            let reader = SegmentReader::open(&file).unwrap();
            let index = SlotIndex::open(&reader).unwrap().unwrap();
            let slot = index.field(PRED, 5, format.modality()).unwrap();
            assert_eq!(slot.spec.digest(), imported.digest());
            assert_eq!(slot.row(0).unwrap().value, changed.value);
            assert_eq!(sealed_rows(&db, &published).await[0].value, field.value);
        });
    }
}
