//! Downstream-only MSRV probe. The orchestrator supplies path dependencies.
#![forbid(unsafe_code)]

use ontobase_traits::*;
use std::sync::Arc;

fn thread_safe<T: ?Sized + Send + Sync>() {}

fn object_contracts() {
    thread_safe::<dyn StorageBackend>();
    thread_safe::<dyn CatalogControlPlane>();
    thread_safe::<dyn SecurityEvaluator>();
    thread_safe::<dyn ReasoningScheduler>();
    thread_safe::<dyn ActionRuntime>();
    thread_safe::<dyn FederationProvider>();
    thread_safe::<dyn QueryEvidence>();
    thread_safe::<dyn QueryEntailment>();
    thread_safe::<dyn RdfEndpointGrants>();
    thread_safe::<dyn LakeReader>();
    println!("dyn_Send_Sync=10 core=6 auxiliary=4");
}

fn output(name: &str, contents: &[u8]) {
    let hex: String = contents.iter().map(|b| format!("{b:02x}")).collect();
    println!("vector {name} {hex} {}", blake3::hash(contents));
}

fn fact(trust: TrustTier) -> FactRecord {
    FactRecord {
        handle: FactHandle {
            id: FactId::new(0x1234, 0x0102030405).unwrap(),
            tenant: TenantId(0x1234),
            kind: FactKind::Stated,
            namespace: Arc::from("α"),
            trust,
            policy_tags: Arc::new(["z".into(), "a".into()].into_iter().collect()),
        },
        subject: NodeId::Concept(ConceptId::new(0x1234, 0x0102030406).unwrap()),
        predicate: PredId::new(0x89abcdef),
        object: EncodedValue::int64(-2),
        valid: ValidInterval::new(TimestampNs(-3), Some(TimestampNs(5))).unwrap(),
        confidence: Confidence::from_bits(0x3800).unwrap(),
        props_ref: Some(PropsRef(0x0102030405060708)),
    }
}

fn transcripts() {
    let previous = std::array::from_fn(|i| i as u8);
    let mut source = StatedCommit {
        epoch: CommitEpoch(0x0102030405060708),
        schema: SchemaEpoch(0x1122334455667788),
        changes: vec![],
    };
    let native_bytes = |s: &StatedCommit| {
        let mut bytes = vec![];
        s.visit_recovery_v1(&previous, |b| bytes.extend(b));
        bytes
    };
    output("metadata_only", &native_bytes(&source));
    let first = FactChange {
        kind: ChangeKind::Insert,
        fact: fact(TrustTier::UserDirect),
    };
    let mut second = FactChange {
        kind: ChangeKind::Retract,
        fact: fact(TrustTier::ExternalUntrusted),
    };
    second.fact.handle.kind = FactKind::Inferred;
    second.fact.valid = ValidInterval::ALL;
    second.fact.props_ref = None;
    source.changes = vec![first.clone(), second.clone()];
    let native = native_bytes(&source);
    output("stated", &native);
    source.changes.reverse();
    output("reversed_changes", &native_bytes(&source));
    source.changes.reverse();
    let mut rdf = RdfStatedCommit {
        native: source,
        members: vec![],
    };
    let rdf_bytes = |s: &RdfStatedCommit| {
        let mut bytes = vec![];
        s.visit_recovery(&previous, |b| bytes.extend(b));
        bytes
    };
    assert_eq!(rdf_bytes(&rdf), native);
    output("no_rdf", &rdf_bytes(&rdf));
    let mut member = second;
    member.fact.handle.trust = TrustTier::SystemVerified;
    for (name, terms) in [
        (
            "rdf_01",
            b"\"01\"^^<http://www.w3.org/2001/XMLSchema#integer>".as_slice(),
        ),
        (
            "rdf_1",
            b"\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        ),
        (
            "rdf_double",
            b"\"1\"^^<http://www.w3.org/2001/XMLSchema#double>",
        ),
    ] {
        rdf.members = vec![RdfMemberChange {
            change: member.clone(),
            terms: Bytes::from_static(terms),
        }];
        output(name, &rdf_bytes(&rdf));
    }
    let mut extra = first.clone();
    extra.fact.handle.id = FactId::new(0x1234, 0x0102030407).unwrap();
    rdf.members.push(RdfMemberChange {
        change: extra,
        terms: Bytes::from_static(b"<urn:fixture:source>"),
    });
    output("ordered_rdf_members", &rdf_bytes(&rdf));
    rdf.members.reverse();
    output("reversed_rdf_members", &rdf_bytes(&rdf));
    let f = first.fact;
    let mut allocation = Vec::new();
    visit_inferred_allocation_v1(
        &previous,
        f.subject,
        f.predicate,
        f.object,
        f.handle.id,
        |b| allocation.extend(b),
    );
    output("inferred_allocation", &allocation);
}

fn branch() -> BranchName {
    BranchName {
        tenant: TenantId(0x1234),
        name: "β".into(),
    }
}

fn bundle() {
    use BundleObjectKind::*;
    let kinds = [
        Segment {
            id: SegmentId([0xab; 32]),
            node_count: 0x01020304,
        },
        Dictionary,
        Properties,
        Bitemporal,
        DeltaJournal,
        ReasoningRecovery,
        Ontology,
        LakeFile,
    ];
    let mut objects: Vec<_> = kinds
        .into_iter()
        .enumerate()
        .map(|(i, kind)| BundleObject {
            kind,
            digest: [(i + 1) as u8; 32],
            length: (i + 1) as u64,
            references: vec![],
        })
        .collect();
    objects.push(BundleObject {
        kind: Manifest,
        digest: [0; 32],
        length: 0,
        references: objects.iter().map(|o| o.digest).rev().collect(),
    });
    objects.reverse();
    let limits = BundleLimits {
        max_objects: 9,
        max_bytes: 8192,
        max_chunk_bytes: 1024,
    };
    let mut m = BundleManifest {
        source: BranchVersion {
            branch: branch(),
            generation: 5,
            head: CommitEpoch(9),
            schema: SchemaEpoch(3),
        },
        rules: [0x55; 32],
        segment_checkpoint: CommitEpoch(7),
        root: [0; 32],
        objects,
    };
    let contents = m.root_contents(limits).unwrap();
    output("bundle_root", &contents);
    let hash = |b: &[u8]| *blake3::hash(b).as_bytes();
    m.root = hash(&contents);
    m.objects[0].digest = m.root;
    m.objects[0].length = contents.len() as u64;
    m.objects[0].references.reverse();
    m.objects.rotate_left(1);
    m.verify_root(limits, hash).unwrap();
    let mut wrong = m.clone();
    wrong.source.branch.tenant = TenantId(0);
    assert!(wrong.verify_root(limits, hash).is_err());
    let mut wrong = m.clone();
    wrong.objects.last_mut().unwrap().length += 1;
    assert!(wrong.verify_root(limits, hash).is_err());
    m.objects.last_mut().unwrap().references.push([0xff; 32]);
    assert!(m.validate(limits).is_err());
    println!("bundle_root_reorder=identical incorrect_tenant_or_length_or_reference=3/3");
}

fn identities() {
    let key = ActionReceiptKey {
        branch: branch(),
        principal: "p".into(),
        namespace: "n".into(),
        action: "a".into(),
        key: "k".into(),
    };
    let mut altered = key.clone();
    altered.branch.tenant = TenantId(0);
    assert_ne!(key, altered);
    let mut altered = key.clone();
    altered.branch.name = "different".into();
    assert_ne!(key, altered);
    for field in ["principal", "namespace", "action", "key"] {
        let mut altered = key.clone();
        let selected = match field {
            "principal" => &mut altered.principal,
            "namespace" => &mut altered.namespace,
            "action" => &mut altered.action,
            _ => &mut altered.key,
        };
        *selected = "".into();
        assert_ne!(key, altered);
    }
    let lease = WriteLease::issued(branch(), 42, 7);
    assert!(lease.same_grant(&lease.clone()));
    assert!(!lease.same_grant(&WriteLease::issued(branch(), 42, 7)));
    let mut altered = lease.clone();
    altered.token = 8;
    assert!(!lease.same_grant(&altered));
    let issuer = ApprovalAuthority::default();
    let other = ApprovalAuthority::default();
    let approver = AuthContext {
        snapshot: SnapshotView {
            branch: branch(),
            commit: CommitEpoch(8),
            valid_at: None,
        },
        principal: "approver".into(),
        namespace: "n".into(),
        policy_tags: Default::default(),
    };
    let decision = issuer.attest("ticket1".into(), approver);
    assert_eq!(
        issuer.clone().verify(&decision).unwrap().principal.as_ref(),
        "approver"
    );
    assert!(matches!(
        other.verify(&decision),
        Err(Error::PermissionDenied)
    ));
    println!("receipt_key_dimensions=6/6 lease_identity=3/3 approval_issuer=2/2");
}

fn main() {
    object_contracts();
    transcripts();
    bundle();
    identities();
}
