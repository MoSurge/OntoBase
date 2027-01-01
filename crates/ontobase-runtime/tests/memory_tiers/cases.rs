use super::*;
use ontobase_metamodel::{ActionContract, Datatype, Property, Risk};
use ontobase_query::retrieval::RetrievalRequest;
use ontobase_runtime::memory::*;
use ontobase_segment::{graph::GraphBudget, text::TextError};

fn graph() -> GraphBudget {
    GraphBudget {
        max_nodes: 2048,
        max_edges: 8192,
        max_segments: 8,
    }
}
fn rank() -> MemoryRanking {
    MemoryRanking {
        version: 1,
        decay: DecayPolicy::new(0.5, 0.05, 4, 1.0).unwrap(),
        cold_below: 0.4,
    }
}
fn body(r: ActionReceipt) -> ExtractionSource {
    let bytes = r.output.as_chunks::<8>().0;
    ExtractionSource {
        passage: NodeId::from_be_bytes(bytes[0]).unwrap(),
        body: FactId::from_be_bytes(bytes[1]).unwrap(),
    }
}
fn fid(r: &ActionReceipt) -> FactId {
    FactId::from_be_bytes(r.output.as_ref().try_into().unwrap()).unwrap()
}
async fn ppr(db: &OntoBase, ctx: &AuthContext, passage: NodeId) {
    let session = db
        .query_engine(Default::default())
        .unwrap()
        .open(
            ctx.clone(),
            EntailmentRead::ReadMyWrites,
            graph(),
            Default::default(),
        )
        .await
        .unwrap();
    let g = session
        .retrieve(&RetrievalRequest {
            seeds: vec![(node(60), 1.)],
            edge_predicates: vec![p(40)],
            passage_predicates: vec![p(4)],
            ..Default::default()
        })
        .await
        .unwrap();
    let result = g.ppr(Default::default()).unwrap();
    assert!(
        result
            .scores()
            .iter()
            .any(|(n, score)| *n == passage && *score > 0.0)
    );
}
#[test]
fn recall_episode_requires_the_sealed_analyzer_epoch() {
    runtime().block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let (store, builder, mut ctx) =
            builder_with_model(dir.path(), corpus::definition(), None).await;
        let (spec, registry) = custom_analyzer(1);
        let writer = builder.clone().build();
        let v = store.branch_version(&ctx.snapshot.branch).await.unwrap();
        ctx.snapshot.valid_at = Some(TimestampNs(0));
        let episode = Episode {
            generation: v.generation,
            schema: v.schema,
            session: "turn".into(),
            event: "one".into(),
            valid: ValidInterval::new(TimestampNs(0), None).unwrap(),
            body_predicate: p(4),
            model_id: 1,
            text: "episode number one".into(),
            links: vec![],
            policy_tags: Arc::default(),
        };
        let receipt = writer.append_episode(&ctx, &episode, ctl()).await.unwrap();
        ctx.snapshot.commit = receipt.commit;
        let source = body(receipt);
        let hot = ctx.clone();
        let builder = seal_custom_text(&store, builder, &mut ctx, &spec, &registry).await;
        let db = builder.clone().build_with_text_analyzers(registry);

        // The episode has no derived lineage, so its media witness is checked
        // by recall itself, independently of the extraction security wrapper.
        let ids = [source.body];
        let default = builder.clone().build();
        // Compare the hot, default-sealed and custom-sealed projections.
        for (host, view) in [(&default, &hot), (&writer, &ctx), (&db, &ctx)] {
            let rows = host.recall_memory(view, &ids, rank()).await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].fact.handle.id, source.body);
            assert_eq!(rows[0].fact.subject, source.passage);
            assert_eq!(rows[0].tier, MemoryTier::Episodic { model_id: 1 });
            assert_eq!(rows[0].weight, 0.5);
            assert!(rows[0].proofs.is_empty());
        }
        let (_, wrong_epoch) = custom_analyzer(2);
        for host in [default, builder.build_with_text_analyzers(wrong_epoch)] {
            assert!(matches!(
                host.recall_memory(&ctx, &ids, rank()).await,
                Err(Error::Backend { operation: "search full text", source })
                    if matches!(source.downcast_ref::<TextError>(), Some(TextError::Invalid(_)))
            ));
        }
    });
}

#[test]
fn memory_tiers_permissions_decay_temporal_proofs_and_taint() {
    runtime().block_on(tier_contract());
}
async fn tier_contract() {
    let dir = tempfile::tempdir().unwrap();
    let mut schema = corpus::definition();
    schema.immortal.insert(9);
    schema.functional_at_time.insert(41);
    schema.tbox.predicates.insert(
        41,
        Property {
            name: "authority".into(),
            datatype: Datatype::Node,
            domain: None,
            range: None,
        },
    );
    schema.tbox.predicates.insert(
        40,
        Property {
            name: "mentions".into(),
            datatype: Datatype::Node,
            domain: None,
            range: None,
        },
    );
    schema.actions.push(ActionContract {
        name: "dispatch".into(),
        input_class: word(class(1)),
        preconditions: vec![],
        risk: Risk::AutoCommit,
        module_digest: None,
        wire: None,
    });
    let rotation = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
    let (store, db, mut ctx) = open_with_model(dir.path(), schema, Some(rotation.clone())).await;
    let valid = ValidInterval::new(TimestampNs(0), None).unwrap();
    ctx.snapshot.valid_at = Some(TimestampNs(0));
    write(
        &db,
        &mut ctx,
        vec![row(
            800,
            60,
            2,
            EncodedValue::inline_text("subject").unwrap(),
        )],
        MediaBatch::default(),
    )
    .await;
    let v = store.branch_version(&ctx.snapshot.branch).await.unwrap();
    let mut sources = vec![];
    for event in ["one", "two"] {
        let ep = Episode {
            generation: v.generation,
            schema: v.schema,
            session: "turn".into(),
            event: event.into(),
            valid,
            body_predicate: p(4),
            model_id: 1,
            text: format!("episode number {event}").into(),
            links: vec![EpisodeLink {
                predicate: p(40),
                entity: node(60),
                witness: id(800),
            }],
            policy_tags: Arc::default(),
        };
        let receipt = db.append_episode(&ctx, &ep, ctl()).await.unwrap();
        ctx.snapshot.commit = receipt.commit;
        assert_eq!(db.append_episode(&ctx, &ep, ctl()).await.unwrap(), receipt);
        sources.push(body(receipt));
    }
    ppr(&db, &ctx, sources[0].passage).await;
    let sealed = store
        .compact(&ctx.snapshot.branch, Default::default())
        .await
        .unwrap();
    ctx.snapshot.commit = sealed.snapshot.commit;
    db.reasoner()
        .submit_committed(&ctx.snapshot.branch, ctx.snapshot.commit)
        .await
        .unwrap();
    ppr(&db, &ctx, sources[0].passage).await;
    let proof = |i: usize| ExtractionSupport {
        source: sources[i],
        evidence: vec![id(800)],
    };
    for direct_first in [true, false] {
        let slot = MemorySlot {
            subject: node(if direct_first { 71 } else { 72 }),
            predicate: p(41),
        };
        let mut cmd = SlotCommand {
            generation: v.generation,
            schema: v.schema,
            key: format!("first-{direct_first}").into(),
            slot,
            at: TimestampNs(0),
            value: Some(EncodedValue::node(node(60))),
            trust: TrustTier::ExternalUntrusted,
            policy_tags: Arc::default(),
            origins: if direct_first { vec![] } else { vec![proof(0)] },
        };
        let published = db.transition_memory(&ctx, &cmd, ctl()).await.unwrap();
        ctx.snapshot.commit = published.commit;
        cmd.origins = if direct_first { vec![proof(1)] } else { vec![] };
        cmd.key = format!("mixed-{direct_first}").into();
        assert!(matches!(
            db.transition_memory(&ctx, &cmd, ctl()).await,
            Err(Error::MemoryTimelineConflict)
        ));
        assert_eq!(
            store
                .branch_version(&ctx.snapshot.branch)
                .await
                .unwrap()
                .head,
            published.commit
        );
    }
    let mut job = Consolidation {
        generation: v.generation,
        schema: v.schema,
        source_epoch: ctx.snapshot.commit,
        key: "job-1".into(),
        version: 1,
        tier: MemoryTier::Semantic,
        subject: node(60),
        class: ConceptId::new(7, 1).unwrap(),
        predicate: p(5),
        document: Bytes::from_static(
            br#"{"identity":["subject"],"title":["result"],"status":["draft"]}"#,
        ),
        valid,
        policy_tags: Arc::default(),
        origins: vec![proof(0), proof(0)],
    };
    let mut queue = ConsolidationQueue::new(2, 1 << 20, 1).unwrap();
    let task = queue
        .enqueue(ConsolidationTrigger::SessionEnd, &ctx, &job, ctl())
        .unwrap();
    let attempt = queue.run_next(&db).await.unwrap();
    assert_eq!(attempt.id, task);
    assert_eq!(attempt.attempt, 1);
    assert!(!attempt.retry_queued);
    let first = attempt.result.unwrap();
    ctx.snapshot.commit = first.commit;
    assert_eq!(
        db.consolidate_memory(&ctx, &job, ctl()).await.unwrap(),
        first
    );
    let target = fid(&first);
    let mut old = ctx.clone();
    for (n, expected) in [0.55, 0.275, 0.1375].into_iter().enumerate() {
        old.snapshot.valid_at = Some(TimestampNs(n as i64 * 1_000_000_000));
        let rows = db.recall_memory(&old, &[target], rank()).await.unwrap();
        assert_eq!(rows[0].proofs.len(), 1);
        assert!((rows[0].weight - expected).abs() < 1e-12);
    }
    job.key = "job-2".into();
    job.origins = vec![proof(1)];
    job.source_epoch = ctx.snapshot.commit;
    let second = db.consolidate_memory(&ctx, &job, ctl()).await.unwrap();
    assert_eq!(fid(&second), target);
    ctx.snapshot.commit = second.commit;
    assert_eq!(
        db.recall_memory(&ctx, &[target], rank()).await.unwrap()[0]
            .proofs
            .len(),
        2
    );
    job.key = "skill".into();
    job.tier = MemoryTier::Procedural {
        template_version: 3,
        catalog_object: "dispatch".into(),
    };
    job.predicate = p(9);
    job.source_epoch = ctx.snapshot.commit;
    let skill = db.consolidate_memory(&ctx, &job, ctl()).await.unwrap();
    ctx.snapshot.commit = skill.commit;
    let mut late = ctx.clone();
    late.snapshot.valid_at = Some(TimestampNs(2_000_000_000));
    let mut decision = db
        .action_context(
            late.clone(),
            TrustTier::UserDirect,
            graph(),
            Default::default(),
        )
        .await
        .unwrap();
    let read = decision
        .recall_memory(&[fid(&skill)], rank())
        .await
        .unwrap();
    assert_eq!(read[0].tier, job.tier);
    assert_eq!(read[0].weight, 0.55);
    assert!(!read[0].cold_candidate);
    assert!(matches!(
        decision
            .invoke("dispatch".into(), "blocked".into(), Arc::from([]))
            .await
            .unwrap(),
        ActionOutcome::ApprovalRequired
    ));
    assert_eq!(
        store
            .branch_version(&ctx.snapshot.branch)
            .await
            .unwrap()
            .head,
        skill.commit
    );
    assert_eq!(
        store
            .branch_version(&ctx.snapshot.branch)
            .await
            .unwrap()
            .schema,
        v.schema
    );
    let mut high = late.clone();
    high.policy_tags.insert("private".into());
    let access = db
        .record_memory_access(&high, target, "access", ctl())
        .await
        .unwrap();
    high.snapshot.commit = access.commit;
    assert!(
        (db.recall_memory(&high, &[target], rank()).await.unwrap()[0].weight - 0.6).abs() < 1e-12
    );
    late.snapshot.commit = access.commit;
    assert!(
        (db.recall_memory(&late, &[target], rank()).await.unwrap()[0].weight - 0.15).abs() < 1e-12
    );
    high.snapshot.commit = skill.commit;
    assert!(
        (db.recall_memory(&high, &[target], rank()).await.unwrap()[0].weight - 0.15).abs() < 1e-12
    );
    high.snapshot.commit = access.commit;
    high.snapshot.valid_at = Some(TimestampNs(1_000_000_000));
    assert!(
        (db.recall_memory(&high, &[target], rank()).await.unwrap()[0].weight - 0.3).abs() < 1e-12
    );
    ctx.snapshot.commit = access.commit;
    // The policy service rotates its grant fingerprint without changing any
    // caller-supplied fields. Historical reads use the original policy domain.
    let split = db
        .record_memory_access(&ctx, target, "rotation-boundary", ctl())
        .await
        .unwrap();
    rotation.store(split.commit.0, std::sync::atomic::Ordering::Release);
    high.snapshot.valid_at = late.snapshot.valid_at;
    assert!(
        (db.recall_memory(&high, &[target], rank()).await.unwrap()[0].weight - 0.6).abs() < 1e-12
    );
    high.snapshot.commit = split.commit;
    assert!(
        (db.recall_memory(&high, &[target], rank()).await.unwrap()[0].weight - 0.15).abs() < 1e-12
    );
    ctx.snapshot.commit = split.commit;
    for (i, source) in sources.iter().enumerate() {
        let receipt = db
            .end_episode(
                &ctx,
                *source,
                Some(TimestampNs(1_000_000_000)),
                &format!("shorten-{i}"),
                ctl(),
            )
            .await
            .unwrap();
        ctx.snapshot.commit = receipt.commit;
        late.snapshot.commit = receipt.commit;
        let surviving = db.recall_memory(&late, &[target], rank()).await.unwrap();
        if i == 0 {
            assert_eq!(surviving[0].proofs.len(), 1)
        } else {
            assert!(surviving.is_empty());
            assert!(
                db.recall_memory(&late, &[fid(&skill)], rank())
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(
            db.recall_memory(&ctx, &[target], rank()).await.unwrap()[0]
                .proofs
                .len(),
            2
        );
    }
    assert_eq!(
        db.recall_memory(&old, &[target], rank()).await.unwrap()[0]
            .proofs
            .len(),
        1
    );
    // An ordinary graph-only withdrawal must invalidate this episode as
    // evidence even while its older text field is still physically present.
    let previous_ctx = ctx.clone();
    let prior = store
        .decision_facts(&ctx.snapshot, &[sources[0].body])
        .await
        .unwrap()
        .remove(0);
    let deleted = db
        .apply_and_entail(
            WriteBatch {
                changes: vec![FactChange {
                    kind: ChangeKind::Retract,
                    fact: prior,
                }],
                ..Default::default()
            },
            WriteOptions {
                branch: ctx.snapshot.branch.clone(),
                expected_head: Some(ctx.snapshot.commit),
            },
        )
        .await
        .unwrap();
    deleted.entailment.unwrap();
    ctx.snapshot.commit = deleted.source;
    assert_eq!(
        db.recall_memory(&ctx, &[target], rank()).await.unwrap()[0]
            .proofs
            .len(),
        1
    );
    assert!(
        db.recall_memory(&ctx, &[sources[0].body], rank())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        db.recall_memory(&previous_ctx, &[target], rank())
            .await
            .unwrap()[0]
            .proofs
            .len(),
        2
    );
    let mut officer = ctx.clone();
    officer.policy_tags.insert("officer".into());
    let private = Episode {
        generation: v.generation,
        schema: v.schema,
        session: "vault".into(),
        event: "private".into(),
        valid,
        body_predicate: p(4),
        model_id: 1,
        text: "private source".into(),
        links: vec![],
        policy_tags: Arc::new(officer.policy_tags.clone()),
    };
    let secret = db.append_episode(&officer, &private, ctl()).await.unwrap();
    officer.snapshot.commit = secret.commit;
    job.key = "private-skill".into();
    job.source_epoch = officer.snapshot.commit;
    job.origins = vec![ExtractionSupport {
        source: body(secret),
        evidence: vec![],
    }];
    let combined = db.consolidate_memory(&officer, &job, ctl()).await.unwrap();
    assert_eq!(fid(&combined), fid(&skill));
    officer.snapshot.commit = combined.commit;
    officer.snapshot.valid_at = late.snapshot.valid_at;
    assert_eq!(
        db.recall_memory(&officer, &[fid(&skill)], rank())
            .await
            .unwrap()[0]
            .weight,
        0.55
    );
    let mut revoked = officer.clone();
    revoked.policy_tags.clear();
    assert!(
        db.recall_memory(&revoked, &[fid(&skill)], rank())
            .await
            .unwrap()
            .is_empty()
    );
    let path = dir.path();
    drop(db);
    drop(store);
    let (_, reopened, _) = open(path).await;
    assert!(matches!(
        reopened
            .record_memory_access(&officer, fid(&skill), "unsupported", ctl())
            .await,
        Err(Error::Unsupported { .. })
    ));
    high.snapshot.commit = access.commit;
    assert!(
        (reopened
            .recall_memory(&high, &[target], rank())
            .await
            .unwrap()[0]
            .weight
            - 0.15)
            .abs()
            < 1e-12
    );
    assert_eq!(
        reopened
            .recall_memory(&old, &[target], rank())
            .await
            .unwrap()[0]
            .proofs
            .len(),
        1
    );
    assert!(
        reopened
            .recall_memory(&late, &[target], rank())
            .await
            .unwrap()
            .is_empty()
    );
    println!(
        "public_episodes=2 private_episodes=1 PPR=L0+sealed semantic_alternatives=2 closed_sources=2 hidden_access_changes=0 rotated_grant_heat_leaks=0 old_snapshot_changes=0 procedural_gate=approval"
    );
}
