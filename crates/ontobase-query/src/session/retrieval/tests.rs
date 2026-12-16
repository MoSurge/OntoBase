use super::*;
use ontobase_id::EntityId;

#[test]
fn visible_incidence_collisions_only_add_exact_probes()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let a = NodeId::Entity(EntityId::new(1, 1)?);
    let b = NodeId::Entity(EntityId::new(1, 2)?);
    let mut rows = RdfQueryRows::default();
    for (id, predicate) in [31, 63, u32::MAX, 32].into_iter().enumerate() {
        rows.stated.push(FactRecord {
            handle: FactHandle {
                id: FactId::new(1, id as u64 + 1)?,
                tenant: TenantId(1),
                namespace: "public".into(),
                kind: FactKind::Stated,
                trust: TrustTier::ExternalUntrusted,
                policy_tags: Default::default(),
            },
            subject: a,
            predicate: PredId::new(predicate),
            object: EncodedValue::node(b),
            valid: ValidInterval::at(TimestampNs(20)),
            confidence: Confidence::ONE,
            props_ref: None,
        });
    }
    let ctx = AuthContext {
        snapshot: SnapshotView {
            branch: BranchName {
                tenant: TenantId(1),
                name: "main".into(),
            },
            commit: CommitEpoch(1),
            valid_at: Some(TimestampNs(20)),
        },
        principal: "reader".into(),
        namespace: "public".into(),
        policy_tags: Default::default(),
    };
    let domain = Domain::new(
        rows,
        ctx,
        GraphBudget {
            max_segments: 8,
            max_nodes: 4096,
            max_edges: 16384,
        },
        &mut ReasoningBudget::default(),
    )?;
    let missing = PredId::new(95);
    assert!(
        domain
            .graph_posting(Probe {
                subject: Some(a),
                object: None,
                predicate: missing,
                direction: ProbeDirection::Outgoing
            })
            .is_empty()
    );
    let graph = ReadGraph::Domain(Box::new(domain));
    let mut request = RetrievalRequest {
        seeds: vec![(a, 1.0)],
        edge_predicates: vec![missing, PredId::new(31), PredId::new(63), PredId::new(32)],
        ..Default::default()
    };
    let pool: Arc<dyn MemoryPool> = Arc::new(FairSpillPool::new(1 << 20));
    let limits = JoinContext::new(Default::default(), &pool)?;
    let before = limits.remaining_bytes();
    let Some(index) = Presence::new(&graph, &request, &limits)? else {
        panic!("expected an incidence map")
    };
    assert_eq!(index.masks[&a], (1 << 62) | 1);
    assert_eq!(index.masks[&b], (1 << 63) | 2);
    assert_ne!(index.masks[&a] & Presence::bit(missing), 0);
    assert_eq!(index.empty_cost, 5);
    drop(index);
    assert_eq!(limits.remaining_bytes(), before);
    let small = JoinContext::new(
        JoinOptions {
            max_bytes: 1024,
            ..Default::default()
        },
        &pool,
    )?;
    assert!(Presence::new(&graph, &request, &small)?.is_none());
    assert_eq!(small.remaining_bytes(), 1024);
    request.ontology_predicates.push(missing);
    assert!(Presence::new(&graph, &request, &limits)?.is_none());
    Ok(())
}
