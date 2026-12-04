use super::*;
use ontobase_metamodel::{SlotFormat, SlotMetric, VectorSlotAnchor};
use ontobase_traits::media_v2 as v2;

async fn read_slots(f: &Fixture, epoch: CommitEpoch, event: u8) -> (Value, Value) {
    let caller = host_event(event);
    let control = CallCancel::default();
    let slot = |modality, extra: Value| {
        let mut value = json!({"modality":modality,"predicate":"00000004","model_id":"paired"});
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        value
    };
    let multi = slot("multi_vector", json!({"tokens":[[1.,0.],[0.,1.]]}));
    let binary = slot("binary", json!({"bytes_base64":"AAAAAAAAAAM="}));
    let query = |slots| json!({"scope":{"branch":"main","commit":epoch.0.to_string(),"valid_at_ns":"10"},"query":{"slots":slots},"top_k":10});
    let a = f
        .service
        .call(
            &caller,
            "onto_ground_entities",
            query(vec![multi.clone()]),
            &control,
        )
        .await
        .unwrap();
    let b = f
        .service
        .call(
            &caller,
            "onto_ground_entities",
            query(vec![binary.clone()]),
            &control,
        )
        .await
        .unwrap();
    let both = f
        .service
        .call(
            &caller,
            "onto_ground_entities",
            query(vec![multi, binary]),
            &control,
        )
        .await
        .unwrap();
    assert_eq!(both["hits"][0]["entity"], node_hex(node(2)));
    assert!(both["hits"][0]["score"].as_f64().unwrap() > b["hits"][0]["score"].as_f64().unwrap());
    let mut action = invoke(both["context_id"].as_str().unwrap());
    action["args"]["stamp"] = json!(epoch.0.to_string());
    let outcome = f
        .service
        .call(&caller, "onto_invoke_action", action, &control)
        .await
        .unwrap();
    assert_eq!(outcome["status"], "hitl_approval_required");
    assert_eq!((f.guest.guest_calls(), f.guest.commit_attempts()), (0, 0));
    (a["hits"].clone(), b["hits"].clone())
}

async fn twin(hidden: bool) -> (Value, Value) {
    let dir = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalStorage::open(dir.path(), [PredId::new(3)]).unwrap());
    let branch = local.ensure_main(TENANT).unwrap();
    let mut ontology = model();
    for format in [
        SlotFormat::MultiVector {
            token_dim: 2,
            metric: SlotMetric::InnerProduct,
        },
        SlotFormat::Binary {
            bits: 8,
            metric: SlotMetric::Tanimoto,
        },
    ] {
        ontology.vector_slots.push(VectorSlotAnchor {
            owner_class: u64::from_be_bytes(class().to_be_bytes()),
            predicate: 4,
            model: "paired".into(),
            physical_model_id: 8,
            format,
        });
    }
    local.register_ontology(TENANT, &ontology).unwrap();
    let mut next = local.read_manifest(&branch, None).await.unwrap();
    let expected_head = next.commit;
    next.schema = SchemaEpoch(1);
    next.commit.0 += 1;
    local
        .commit_manifest(ManifestDelta {
            expected_head,
            next,
        })
        .await
        .unwrap();
    let f = seed::<false>(local.clone(), local.clone(), branch.clone(), hidden).await;
    let mut writes = WriteBatch::default();
    let mut fields = vec![];
    for s in if hidden { vec![1, 2, 9] } else { vec![1, 2] } {
        for (index, (format, value)) in [
            (
                v2::FieldFormat::MultiVector {
                    token_dim: 2,
                    metric: v2::VectorMetric::InnerProduct,
                },
                v2::FieldValue::MultiVector(if s == 1 {
                    vec![vec![-1., -1.].into()].into()
                } else {
                    vec![vec![s as f32, 0.].into(), vec![0., 1.].into()].into()
                }),
            ),
            (
                v2::FieldFormat::Binary {
                    bits: 8,
                    metric: v2::VectorMetric::Tanimoto,
                },
                v2::FieldValue::Binary(
                    (if s == 1 { 0_u64 } else { 3_u64 })
                        .to_be_bytes()
                        .to_vec()
                        .into(),
                ),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let id = s * 10 + index as u64 + 200;
            let mut row = fact(
                id,
                s,
                4,
                EncodedValue::int64(id as i64),
                TrustTier::ExternalUntrusted,
            );
            if s == 9 {
                row.fact.handle.namespace = "secret".into();
            }
            fields.push(v2::FieldChange {
                fact: row.fact.clone(),
                model_id: 8,
                format,
                value: Some(value),
            });
            writes.changes.push(row);
        }
    }
    // Seal enough overlapping witnesses to require coarse nomination. The
    // two live candidates below enter through L0 on the first query.
    let mut prior = WriteBatch::default();
    let mut prior_fields = Vec::new();
    let format = v2::FieldFormat::MultiVector {
        token_dim: 2,
        metric: v2::VectorMetric::InnerProduct,
    };
    let spec =
        ontobase_segment::vector::v3::SlotSpec::new(PredId::new(4), 8, format, None).unwrap();
    let shadow_rows = 256;
    assert!(spec.rerank_limit(shadow_rows) < shadow_rows);
    for n in 1..=shadow_rows as u64 {
        let mut row = fact(
            1000 + n,
            1,
            4,
            EncodedValue::int64(1000 + n as i64),
            TrustTier::UserDirect,
        );
        row.fact.valid = ValidInterval::new(TimestampNs(-(n as i64)), None).unwrap();
        prior_fields.push(v2::FieldChange {
            fact: row.fact.clone(),
            model_id: 8,
            format,
            value: Some(v2::FieldValue::MultiVector(
                vec![vec![-2., -2.].into()].into(),
            )),
        });
        prior.changes.push(row);
    }
    local
        .apply_multimodal_v2(
            prior,
            v2::MediaBatch {
                nodes: vec![],
                fields: prior_fields,
            },
            WriteOptions {
                branch: branch.clone(),
                expected_head: Some(CommitEpoch(2)),
            },
        )
        .await
        .unwrap();
    let checkpoint = local
        .compact(&branch, Default::default())
        .await
        .unwrap()
        .snapshot;
    let epoch = local
        .apply_multimodal_v2(
            writes,
            v2::MediaBatch {
                nodes: vec![],
                fields,
            },
            WriteOptions {
                branch: branch.clone(),
                expected_head: Some(checkpoint.commit),
            },
        )
        .await
        .unwrap();
    f.host
        .reasoner()
        .submit_committed(&branch, epoch)
        .await
        .unwrap();
    let hot = read_slots(&f, epoch, 13).await;
    local.compact(&branch, Default::default()).await.unwrap();
    let sealed = local.read_manifest(&branch, None).await.unwrap();
    assert!(!sealed.segments.is_empty());
    f.host
        .reasoner()
        .submit_committed(&branch, sealed.commit)
        .await
        .unwrap();
    assert_eq!(read_slots(&f, sealed.commit, 14).await, hot);
    assert_eq!(read_slots(&f, epoch, 15).await, hot);
    hot
}

#[test]
fn authorized_vector_slots_merge_l0_and_revision_three_without_hidden_evidence() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let clean = twin(false).await;
            let hidden = twin(true).await;
            assert_eq!(clean, hidden);
            for hits in [clean.0, clean.1] {
                let hits = hits.as_array().unwrap();
                assert_eq!(hits.len(), 2);
                assert_eq!(hits[0]["entity"], node_hex(node(2)));
                assert_eq!(hits[1]["entity"], node_hex(node(1)));
            }
        });
}
