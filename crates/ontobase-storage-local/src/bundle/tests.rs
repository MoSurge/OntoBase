use super::*;
use futures_executor::block_on;
use ontobase_id::EntityId;
use std::{future::poll_fn, ops::Bound::Unbounded, path::Path, process::Command, time::Duration};

const LIMIT: BundleLimits = BundleLimits {
    max_objects: 256,
    max_bytes: 32 << 20,
    max_chunk_bytes: 65536,
};

#[test]
fn bundle_crash_cuts_resume_in_a_new_process() {
    const TARGET: &str = "ONTOBASE_TEST_WAL_DIRECTORY";
    const SRC: &str = "ONTOBASE_TEST_BUNDLE_SOURCE";
    if let Some(source) = std::env::var_os(SRC) {
        block_on(async {
            let (src, name) = open(Path::new(&source));
            let (dst, to) = open(Path::new(&std::env::var_os(TARGET).unwrap()));
            let m = src
                .export_bundle(&src.branch_version(&name).await.unwrap(), LIMIT)
                .await
                .unwrap();
            let target = dst.branch_version(&to).await.unwrap();
            copy(&src, &dst, &target, &m).await;
            dst.import_bundle(&target, &m, LIMIT).await.unwrap();
        });
        panic!("bundle interruption point not reached");
    }
    let source = tempfile::tempdir().unwrap();
    let (v, m) = block_on(async {
        let (src, name) = open(source.path());
        let (v, _) = seed(&src, &name).await;
        let m = src.export_bundle(&v, LIMIT).await.unwrap();
        (v, m)
    });
    for cut in ["bundle-staged", "before-bundle", "after-bundle"] {
        let target = tempfile::tempdir().unwrap();
        let snapshot = block_on(async {
            let (dst, name) = open(target.path());
            dst.branch_version(&name).await.unwrap()
        });
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "bundle::tests::bundle_crash_cuts_resume_in_a_new_process",
                "--nocapture",
            ])
            .env("ONTOBASE_TEST_WAL_CUT", cut)
            .env(TARGET, target.path())
            .env(SRC, source.path())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(72),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        block_on(async {
            let (dst, to) = open(target.path());
            let state = dst.branch_version(&to).await.unwrap();
            assert_eq!(
                state.head,
                if cut == "after-bundle" {
                    v.head
                } else {
                    CommitEpoch(0)
                }
            );
            if cut == "bundle-staged" {
                assert!(dst.import_bundle(&snapshot, &m, LIMIT).await.is_err());
                let (src, _) = open(source.path());
                copy(&src, &dst, &snapshot, &m).await;
            }
            let restored = dst.import_bundle(&snapshot, &m, LIMIT).await.unwrap();
            assert_eq!(restored.commit, v.head);
            assert_eq!(
                dst.import_bundle(&snapshot, &m, LIMIT)
                    .await
                    .unwrap()
                    .commit,
                v.head
            );
            eprintln!(
                "process_cut={cut} exit=72 durable_head={} restored={} replay_same=true",
                state.head.0, v.head.0
            );
        });
    }
}
const FIELD: PredId = PredId::new(7);
fn open(path: &Path) -> (LocalStorage, BranchName) {
    let db = LocalStorage::open(path, [FIELD]).unwrap();
    let name = db.ensure_main(TenantId(1)).unwrap();
    (db, name)
}
fn row(seq: u64) -> FactChange {
    let node = |n| NodeId::Entity(EntityId::new(1, n).unwrap());
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            handle: FactHandle {
                tenant: TenantId(1),
                id: FactId::new(1, seq).unwrap(),
                namespace: "memory".into(),
                kind: FactKind::Stated,
                trust: TrustTier::ExternalUntrusted,
                policy_tags: Default::default(),
            },
            subject: node(seq),
            predicate: FIELD,
            object: EncodedValue::node(node(2)),
            valid: ValidInterval::new(TimestampNs(-3), None).unwrap(),
            confidence: Confidence::ONE,
            props_ref: Some(PropsRef(seq)),
        },
    }
}
async fn seed(db: &LocalStorage, name: &BranchName) -> (BranchVersion, u64) {
    let text = "dictionary payload preserving its complete identity";
    let id = db.intern_text(name, text).await.unwrap();
    let mut dict = row(2);
    dict.fact.object = EncodedValue::dict_ref(id);
    let opts = WriteOptions {
        branch: name.clone(),
        expected_head: None,
    };
    let m = WriteBatch {
        changes: vec![row(1), dict],
        properties: (1..=2)
            .map(|n| PropertyBlock {
                id: PropsRef(n),
                fields: [(FIELD, Bytes::copy_from_slice(&n.to_be_bytes()))].into(),
            })
            .collect(),
    };
    db.apply_batch(m, opts.clone()).await.unwrap();
    db.compact(name, CompactionOptions::default())
        .await
        .unwrap();
    let mut short = row(1);
    short.fact.valid = ValidInterval::new(TimestampNs(-3), Some(TimestampNs(5))).unwrap();
    let graph = row(3);
    let media = MediaBatch {
        nodes: vec![(graph.fact.subject, true)],
        fields: vec![
            FieldChange {
                fact: graph.fact.clone(),
                model_id: 3,
                format: FieldFormat::Text,
                value: Some(FieldValue::Text("a durable passage".into())),
            },
            FieldChange {
                fact: graph.fact.clone(),
                model_id: 4,
                format: FieldFormat::Dense {
                    dim: 2,
                    bit_width: 4,
                    metric: VectorMetric::SquaredL2,
                },
                value: Some(FieldValue::Dense(vec![0.5, -0.25].into())),
            },
        ],
    };
    db.apply_multimodal(
        WriteBatch {
            changes: vec![short, graph],
            properties: vec![PropertyBlock {
                id: PropsRef(3),
                fields: [(FIELD, Bytes::from_static(b"prop"))].into(),
            }],
        },
        media,
        opts,
    )
    .await
    .unwrap();
    (db.branch_version(name).await.unwrap(), id)
}
async fn copy(
    source: &LocalStorage,
    dest: &LocalStorage,
    target: &BranchVersion,
    m: &BundleManifest,
) {
    for o in &m.objects {
        let mut parts = Vec::new();
        for offset in (0..o.length).step_by(2048) {
            let len = (o.length - offset).min(2048) as u32;
            let bytes = source
                .read_bundle_chunk(&m.source, o, offset, len)
                .await
                .unwrap();
            parts.push(BundleChunk {
                digest: o.digest,
                offset,
                bytes,
            });
        }
        for c in parts.into_iter().rev() {
            dest.stage_bundle_chunk(target, m, c.clone(), LIMIT)
                .await
                .unwrap();
            dest.stage_bundle_chunk(target, m, c, LIMIT).await.unwrap();
        }
    }
}
async fn view(db: &LocalStorage, scope: &BranchName, e: u64, t: Option<i64>) -> Vec<String> {
    let snap = SnapshotView {
        branch: scope.clone(),
        commit: CommitEpoch(e),
        valid_at: t.map(TimestampNs),
    };
    let mut results = Vec::new();
    let target = row(1).fact.object;
    for mut stream in [
        db.scan_spo(
            SpoRange {
                start: Unbounded,
                end: Unbounded,
            },
            snap.clone(),
        )
        .await
        .unwrap(),
        db.scan_pos(
            PosRange {
                predicate: FIELD,
                kind: FactKind::Stated,
                start: Unbounded,
                end: Unbounded,
            },
            snap.clone(),
        )
        .await
        .unwrap(),
        db.scan_osp(
            OspRange {
                object: target,
                kind: FactKind::Stated,
                start: Unbounded,
                end: Unbounded,
            },
            snap.clone(),
        )
        .await
        .unwrap(),
    ] {
        let mut bytes = Vec::new();
        while let Some(r) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            let r = r.unwrap();
            bytes.extend(r.committed_at.0.to_be_bytes());
            ontobase_segment::witness::write_fact(
                &mut bytes,
                scope.tenant,
                &r.fact,
                ChangeKind::Insert,
            )
            .unwrap();
        }
        results.push(blake3::hash(&bytes).to_string());
    }
    results.push(format!(
        "{:?}",
        db.l0_delta_overlay(snap.clone()).await.unwrap().changes
    ));
    results.push(format!(
        "{:?}",
        db.media_delta(&snap, CommitEpoch(0)).await.unwrap()
    ));
    results
}
#[test]
fn fresh_database_restores_source_history_and_replays_after_reopen() {
    block_on(async {
        let s = tempfile::tempdir().unwrap();
        let t = tempfile::tempdir().unwrap();
        let (src, name) = open(s.path());
        let (dst, to) = open(t.path());
        let (v, dict) = seed(&src, &name).await;
        let m = src.export_bundle(&v, LIMIT).await.unwrap();
        let target = dst.branch_version(&to).await.unwrap();
        copy(&src, &dst, &target, &m).await;
        let lease = dst
            .acquire_write_lease(&target, Duration::from_secs(120))
            .await
            .unwrap();
        let published = dst
            .import_bundle_fenced(&target, &m, LIMIT, &lease, "restore")
            .await
            .unwrap();
        assert_eq!(published.commit, v.head);
        // A second valid package at the same commit, with a different dictionary,
        // must not claim the first import's durable idempotency receipt.
        src.intern_text(&name, "another independently content-addressed word")
            .await
            .unwrap();
        let alternate = src.export_bundle(&v, LIMIT).await.unwrap();
        assert_ne!(m.root, alternate.root);
        assert!(matches!(
            dst.import_bundle_fenced(&target, &alternate, LIMIT, &lease, "restore")
                .await,
            Err(Error::IdempotencyConflict)
        ));
        for o in &m.objects {
            if let BundleObjectKind::Segment { id, node_count } = o.kind {
                let s = dst.segments.open(id).unwrap();
                assert_eq!(s.node_count, node_count);
                assert_eq!(digest(&s.contents), o.digest);
            }
        }
        let points = [
            None,
            Some(-1),
            Some(0),
            Some(4),
            Some(5),
            Some(7),
            Some(8),
            Some(9),
            Some(i64::MAX),
        ];
        let mut expected = Vec::new();
        for e in 0..=v.head.0 {
            for t in points {
                expected.push((e, t, view(&src, &name, e, t).await));
            }
        }
        drop(src);
        s.close().unwrap();
        drop(dst);
        let (dst, to) = open(t.path());
        assert_eq!(
            dst.resolve_text(&to, dict).await.unwrap(),
            "dictionary payload preserving its complete identity"
        );
        let checks = expected.len() * 5;
        for (e, t, prior) in expected {
            assert_eq!(view(&dst, &to, e, t).await, prior);
        }
        let current = dst.branch_version(&to).await.unwrap();
        let lease = dst
            .acquire_write_lease(&current, Duration::from_secs(120))
            .await
            .unwrap();
        assert_eq!(
            dst.import_bundle_fenced(&target, &m, LIMIT, &lease, "restore")
                .await
                .unwrap()
                .commit,
            v.head
        );
        let ctr = ActionControl::new(Duration::from_secs(10));
        ctr.cancel();
        assert_eq!(
            dst.import_bundle_controlled(&target, &m, LIMIT, &lease, "restore", &ctr)
                .await
                .unwrap()
                .commit,
            v.head
        );
        eprintln!(
            "fresh_target=1 removed_source=1 reopened=1 epochs={} time_points=9 readers=5 comparisons={checks} differences=0",
            v.head.0 + 1
        );
    });
}
#[test]
fn external_stream_checkpoint_requires_a_portable_raw_archive() {
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let (store, name) = open(dir.path());
        let branch = store.active_branch(&name).unwrap();
        let partition = [0x35; 32];
        let key = [branch.scope.as_slice(), &partition].concat();
        let version = store.branch_version(&name).await.unwrap();
        let mut batch = store.batch();
        batch.insert(&store.memory_checkpoints, key.clone(), [0; 91].as_slice());
        crate::persist(batch).unwrap();
        assert!(matches!(
            store.export_bundle(&version, LIMIT).await,
            Err(Error::Unsupported { .. })
        ));
        let mut sample = vec![0; 25];
        sample[8..16].copy_from_slice(&1i64.to_be_bytes());
        store
            .save_stream_input(&version, partition, 0, &sample)
            .unwrap();
        // A retained sample cannot authenticate an unrelated checkpoint digest.
        assert!(store.export_bundle(&version, LIMIT).await.is_err());
        let mut cp = [0; 91];
        cp[8] = 1;
        cp[51..83].copy_from_slice(blake3::keyed_hash(&partition, &sample).as_bytes());
        let mut batch = store.batch();
        batch.insert(&store.memory_checkpoints, key, cp.as_slice());
        crate::persist(batch).unwrap();
        assert!(store.export_bundle(&version, LIMIT).await.is_ok());
        eprintln!(
            "external_only_raw_checkpoints_rejected=1 mismatched_checkpoints_rejected=1 verified_checkpoint_raw_pairs=1"
        );
    });
}
#[test]
fn internally_rehashed_bundles_must_replay_their_exact_proof_sources_before_publish() {
    block_on(async {
        let rules = [0x29u8; 32];
        // Two legitimate journals with the same epoch numbering. The second
        // omits the premise entirely from both its source journal and indexes.
        async fn append(
            db: &LocalStorage,
            name: &BranchName,
            include_premise: bool,
        ) -> BranchVersion {
            let mut changes = vec![row(1)];
            if include_premise {
                changes.push(row(2));
            }
            for change in &mut changes {
                change.fact.props_ref = None;
            }
            db.apply_batch(
                WriteBatch {
                    changes,
                    properties: vec![],
                },
                WriteOptions {
                    branch: name.clone(),
                    expected_head: None,
                },
            )
            .await
            .unwrap();
            db.branch_version(name).await.unwrap()
        }
        let reference = tempfile::tempdir().unwrap();
        let (original, n) = open(reference.path());
        let v = append(&original, &n, true).await;
        let mut sum = rules;
        let mut prior = None;
        while let Some(src) = original.read_stated_commit(&n, prior, v.head).unwrap() {
            let mut h = blake3::Hasher::new();
            src.visit_recovery_v1(&sum, |b| {
                h.update(b);
            });
            sum = *h.finalize().as_bytes();
            prior = Some(src.epoch);
        }
        for variant in [
            "valid",
            "missing premise",
            "allocator",
            "base",
            "inferred delta",
            "unsupported",
            "missing lineage",
        ] {
            let private = tempfile::tempdir().unwrap();
            let target = tempfile::tempdir().unwrap();
            let (src, n) = open(private.path());
            let (dst, to) = open(target.path());
            let source = append(
                &src,
                &n,
                !matches!(variant, "missing premise" | "missing lineage"),
            )
            .await;
            let expected = dst.branch_version(&to).await.unwrap();
            if variant == "missing lineage" {
                let derived = row(1).fact;
                let missing = row(2).fact;
                let branch = src.active_branch(&n).unwrap();
                let mut b = src.batch();
                b.insert(
                    &src.extraction_origins,
                    [
                        branch.scope.as_slice(),
                        &derived.handle.id.to_be_bytes(),
                        &source.head.0.to_be_bytes(),
                        &missing.subject.to_be_bytes(),
                        &missing.handle.id.to_be_bytes(),
                    ]
                    .concat(),
                    [],
                );
                crate::persist(b).unwrap();
            } else {
                let mut cert = vec![if variant == "unsupported" { 9 } else { 1 }];
                cert.extend(
                    (if variant == "base" {
                        v.head.0 + 1
                    } else {
                        v.head.0
                    })
                    .to_be_bytes(),
                );
                cert.extend(u64::from(variant == "allocator").to_be_bytes());
                cert.extend(sum);
                let proof = EntailedCheckpoint {
                    epoch: v.head,
                    schema: v.schema,
                    rules,
                    recovery: cert.into(),
                };
                src.publish_entailed(&n, None, proof, vec![]).await.unwrap();
                if variant == "inferred delta" {
                    let branch = src.active_branch(&n).unwrap();
                    let key = [branch.scope.as_slice(), b"C", &v.head.0.to_be_bytes()].concat();
                    let mut bytes = src.inference.get(&key).unwrap().unwrap().to_vec();
                    bytes[41] ^= 0x80;
                    let mut b = src.batch();
                    b.insert(&src.inference, key, bytes);
                    crate::persist(b).unwrap();
                }
            }
            let m = src.export_bundle(&source, LIMIT).await.unwrap();
            validate_manifest(&m, LIMIT).unwrap();
            copy(&src, &dst, &expected, &m).await;
            let result = dst.import_bundle(&expected, &m, LIMIT).await;
            if variant == "valid" {
                assert_eq!(result.unwrap().commit, source.head);
                continue;
            }
            if variant == "unsupported" {
                assert!(matches!(result, Err(Error::Unsupported { .. })));
            } else {
                assert!(result.is_err(), "{variant}");
            }
            drop(dst);
            let (reopened, n) = open(target.path());
            assert_eq!(reopened.branch_version(&n).await.unwrap(), expected);
            assert!(
                reopened
                    .read_entailed_checkpoint(&n, None)
                    .unwrap()
                    .is_none()
            );
        }
        eprintln!(
            "valid_recovery=1 semantic_negative_roots=6 refused_before_publication=6 unchanged_heads_and_watermarks_after_restart=6"
        );
    });
}

#[test]
fn reject_incomplete_corrupt_and_conflicting_retries_without_mutating_head() {
    block_on(async {
        let s = tempfile::tempdir().unwrap();
        let t = tempfile::tempdir().unwrap();
        let (src, name) = open(s.path());
        let (dst, to) = open(t.path());
        let (v, _) = seed(&src, &name).await;
        let m = src.export_bundle(&v, LIMIT).await.unwrap();
        let target = dst.branch_version(&to).await.unwrap();
        assert!(dst.import_bundle(&target, &m, LIMIT).await.is_err());
        let mut cycled = m.clone();
        cycled.objects[0].references.push(m.root);
        assert!(dst.import_bundle(&target, &cycled, LIMIT).await.is_err());
        let short = BundleLimits {
            max_bytes: 1024,
            ..LIMIT
        };
        assert!(dst.import_bundle(&target, &m, short).await.is_err());
        let o = &m.objects[0];
        let c = BundleChunk {
            digest: o.digest,
            offset: o.length,
            bytes: Bytes::from_static(b"X"),
        };
        assert!(dst.stage_bundle_chunk(&target, &m, c, LIMIT).await.is_err());
        let other = dst.ensure_main(TenantId(2)).unwrap();
        let cross = dst.branch_version(&other).await.unwrap();
        assert!(matches!(
            dst.import_bundle(&cross, &m, LIMIT).await,
            Err(Error::PermissionDenied)
        ));
        copy(&src, &dst, &target, &m).await;
        let original = src.read_bundle_chunk(&v, o, 0, 1).await.unwrap()[0];
        assert!(matches!(
            dst.stage_bundle_chunk(
                &target,
                &m,
                BundleChunk {
                    digest: o.digest,
                    offset: 0,
                    bytes: vec![!original].into()
                },
                LIMIT
            )
            .await,
            Err(Error::IdempotencyConflict)
        ));
        let ctr = ActionControl::new(Duration::from_secs(30));
        ctr.cancel();
        let lease = dst
            .acquire_write_lease(&target, Duration::from_secs(30))
            .await
            .unwrap();
        assert!(
            dst.import_bundle_controlled(&target, &m, LIMIT, &lease, "one", &ctr)
                .await
                .is_err()
        );
        let fake = WriteLease::issued(to.clone(), lease.generation, lease.token);
        assert!(matches!(
            dst.import_bundle_fenced(&target, &m, LIMIT, &fake, "one")
                .await,
            Err(Error::Fenced)
        ));
        drop(dst);
        let (dst, to) = open(t.path());
        assert_eq!(dst.branch_version(&to).await.unwrap().head, CommitEpoch(0));
        let mut stale = target.clone();
        stale.generation += 1;
        assert!(matches!(
            dst.import_bundle(&stale, &m, LIMIT).await,
            Err(Error::Fenced)
        ));
        let recreated = BranchName {
            tenant: to.tenant,
            name: "temporary-target".into(),
        };
        dst.create_branch(&to, &recreated).await.unwrap();
        let old = dst.branch_version(&recreated).await.unwrap();
        dst.delete_branch(&old).await.unwrap();
        // A local catalogue retains retired names for pinned historical reads.
        assert!(dst.create_branch(&to, &recreated).await.is_err());
        assert!(dst.import_bundle(&old, &m, LIMIT).await.is_err());
        // Simulate a replacement catalogue which admits that same logical
        // name as a fresh generation. The previous restore token stays fenced.
        let other_catalogue = tempfile::tempdir().unwrap();
        let (replacement, main) = open(other_catalogue.path());
        replacement.create_branch(&main, &recreated).await.unwrap();
        let new = replacement.branch_version(&recreated).await.unwrap();
        assert_ne!(old.generation, new.generation);
        assert!(matches!(
            replacement.import_bundle(&old, &m, LIMIT).await,
            Err(Error::Fenced)
        ));
        assert_eq!(replacement.branch_version(&recreated).await.unwrap(), new);
        let barrier = std::sync::Barrier::new(2);
        let winners = std::thread::scope(|threads| {
            (0..2)
                .map(|i| {
                    let barrier = &barrier;
                    let dst = &dst;
                    let target = &target;
                    let m = &m;
                    threads.spawn(move || {
                        barrier.wait();
                        dst.restore_bundle(target, m, LIMIT, None, &[i], None)
                            .is_ok()
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .filter_map(|h| h.join().unwrap().then_some(()))
                .count()
        });
        assert_eq!(winners, 1);
        eprintln!(
            "malformed_and_scope_cases=10 deleted_recreated_old_generation_refused=1 concurrent_publishers=2 publications=1 initial_head_reopen=0"
        );
    });
}

#[test]
fn missing_typed_dependencies_fail_even_under_a_new_consistent_content_root() {
    block_on(async {
        let source = tempfile::tempdir().unwrap();
        let (db, name) = open(source.path());
        let (version, dict) = seed(&db, &name).await;
        let m = db.export_bundle(&version, LIMIT).await.unwrap();
        let mut objects = Objects::new();
        for o in &m.objects {
            let mut bytes = Vec::new();
            for offset in (0..o.length).step_by(65536) {
                bytes.extend(
                    db.read_bundle_chunk(
                        &version,
                        o,
                        offset,
                        (o.length - offset).min(65536) as u32,
                    )
                    .await
                    .unwrap(),
                );
            }
            objects.insert(o.digest, Bytes::from(bytes));
        }
        let header = coverage(&m.source, m.rules, m.segment_checkpoint).unwrap();
        for (kind, drop_table, drop_key) in [
            (
                BundleObjectKind::Dictionary,
                image::DICTIONARY,
                [b"R".as_slice(), &dict.to_be_bytes()].concat(),
            ),
            (
                BundleObjectKind::Properties,
                image::PROPERTIES,
                PropsRef(1).0.to_be_bytes().to_vec(),
            ),
            (
                BundleObjectKind::DeltaJournal,
                image::JOURNAL,
                1u64.to_be_bytes().to_vec(),
            ),
            (
                BundleObjectKind::Ontology,
                image::CONFIG,
                b"format-pos".to_vec(),
            ),
        ] {
            let mut forged = m.clone();
            let mut data = objects.clone();
            let mut components = [[0; 32]; 6];
            for obj in &mut forged.objects {
                let Ok(g) = group(&obj.kind) else {
                    continue;
                };
                let orig = data.remove(&obj.digest).unwrap();
                let (prefix, tail) = orig.split_at(header.len() + 1);
                let mut r = Cursor(tail);
                let mut raw = prefix.to_vec();
                let mut dropped = false;
                while !r.0.is_empty() {
                    let row = r.0;
                    let [tag] = r.array().unwrap();
                    let key = r.frame().unwrap();
                    let value = r.frame().unwrap();
                    if obj.kind == kind && tag == drop_table && key == drop_key {
                        if tag == image::CONFIG {
                            // A caller can recompute all hashes around a forged
                            // format marker. Only RDF source history justifies v3.
                            let mut format = value.to_vec();
                            format[0] = 3;
                            raw.push(tag);
                            frame(&mut raw, key).unwrap();
                            frame(&mut raw, &format).unwrap();
                        }
                        dropped = true;
                        continue;
                    }
                    if tag == image::CONFIG && key == b"component-coverage/1" {
                        continue;
                    }
                    raw.extend_from_slice(&row[..row.len() - r.0.len()]);
                }
                if obj.kind == kind {
                    assert!(dropped);
                }
                components[usize::from(g) - 1] = digest(&raw);
                obj.digest = digest(&raw);
                obj.length = raw.len() as u64;
                data.insert(obj.digest, raw.into());
            }
            let obj = forged
                .objects
                .iter_mut()
                .find(|x| x.kind == BundleObjectKind::Ontology)
                .unwrap();
            let mut raw = data.remove(&obj.digest).unwrap().to_vec();
            raw.push(image::CONFIG);
            frame(&mut raw, b"component-coverage/1").unwrap();
            frame(&mut raw, components.as_flattened()).unwrap();
            obj.digest = digest(&raw);
            obj.length = raw.len() as u64;
            data.insert(obj.digest, raw.into());
            let refs = forged
                .objects
                .iter()
                .filter(|o| o.kind != BundleObjectKind::Manifest)
                .map(|o| o.digest)
                .collect();
            let root = forged
                .objects
                .iter_mut()
                .find(|o| o.kind == BundleObjectKind::Manifest)
                .unwrap();
            root.references = refs;
            root.digest = [0; 32];
            root.length = 0;
            forged.root = [0; 32];
            let canonical = forged.root_contents(LIMIT).unwrap();
            forged.root = digest(&canonical);
            let root = forged
                .objects
                .iter_mut()
                .find(|o| o.kind == BundleObjectKind::Manifest)
                .unwrap();
            root.digest = forged.root;
            root.length = canonical.len() as u64;
            data.insert(root.digest, canonical);
            validate_manifest(&forged, LIMIT).unwrap();
            let dest = tempfile::tempdir().unwrap();
            let (dst, name) = open(dest.path());
            let target = dst.branch_version(&name).await.unwrap();
            for o in &forged.objects {
                let bytes = &data[&o.digest];
                for (i, b) in bytes.chunks(65536).enumerate() {
                    dst.stage_bundle_chunk(
                        &target,
                        &forged,
                        BundleChunk {
                            digest: o.digest,
                            offset: (i * 65536) as u64,
                            bytes: Bytes::copy_from_slice(b),
                        },
                        LIMIT,
                    )
                    .await
                    .unwrap();
                }
            }
            assert!(dst.import_bundle(&target, &forged, LIMIT).await.is_err());
            drop(dst);
            let (dst, name) = open(dest.path());
            assert_eq!(dst.branch_version(&name).await.unwrap(), target);
        }
        eprintln!(
            "internally_rehashed_semantic_omissions=3 forged_format_markers=1 accepted=0 changed_heads_after_reopen=0"
        );
    });
}
