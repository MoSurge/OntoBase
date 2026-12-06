//! R2. Every rejected request is followed by a new DB handle and a privileged audit.
use ontobase_cli_sdk::{
    Embedded,
    binding::w3c_error,
    interop::{export_rdf, import_rdf},
    mcp::CallCancel,
    rdf::{self, Format, Term, Triple, XSD, profile},
};
use ontobase_metamodel::{
    Datatype, OntologyDefinition, Property,
    shacl::{NodeShape, PathStep, PropertyShape},
};
use ontobase_traits::*;
use std::{path::Path, time::Duration};
const SECRET: &str = "dictionary sentinel present only in the failed payload";
const FORMATS: [Format; 3] = [Format::NTriples, Format::Turtle, Format::JsonLd];
fn schema() -> OntologyDefinition {
    let mut m = OntologyDefinition::new(1, 1);
    let class = u64::from_be_bytes(ConceptId::new(7, 1).unwrap().to_be_bytes());
    m.tbox.classes.insert(class, "urn:Class".into());
    for (id, name, ty) in [
        (1, rdf::RDF_TYPE, Datatype::Node),
        (2, "urn:label", Datatype::Utf8),
        (3, "urn:number", Datatype::Int64),
        (4, "urn:managed", Datatype::Int64),
        (5, "urn:money", Datatype::Decimal128 { scale: 2 }),
    ] {
        m.tbox.predicates.insert(
            id,
            Property {
                name: name.into(),
                datatype: ty,
                domain: None,
                range: None,
            },
        );
    }
    m.functional_at_time.insert(4);
    m.cbox.shapes.push(NodeShape {
        id: "SingleNumber".into(),
        target_classes: vec![class],
        properties: vec![PropertyShape {
            path: vec![PathStep::Forward(3)],
            max_count: Some(1),
            ..Default::default()
        }],
        ..Default::default()
    });
    m
}
async fn open(path: &Path) -> Embedded {
    Embedded::open(path, TenantId(7), "main").await.unwrap()
}
async fn ctx(db: &Embedded) -> AuthContext {
    db.context("operator", "test", None, None).await.unwrap()
}
async fn privileged_audit(
    db: &Embedded,
    view: &SnapshotView,
) -> (Vec<(FactId, CommitEpoch)>, CommitEpoch, blake3::Hash) {
    use futures_util::TryStreamExt;
    let host = db.host();
    let store = host.storage();
    let range = SpoRange {
        start: std::ops::Bound::Unbounded,
        end: std::ops::Bound::Unbounded,
    };
    let rows = store
        .scan_spo(range, view.clone())
        .await
        .unwrap()
        .map_ok(|v| (v.fact.handle.id, v.committed_at))
        .try_collect()
        .await
        .unwrap();
    let cert = store
        .entailed_checkpoint(db.branch(), None)
        .await
        .unwrap()
        .unwrap();
    (rows, cert.epoch, blake3::hash(&cert.recovery))
}
fn iri(k: &str) -> Term {
    Term::Iri(k.into())
}
fn lit(s: &str, dt: &str) -> Term {
    Term::Literal {
        lexical: s.into(),
        datatype: format!("{XSD}{dt}"),
    }
}
fn triple(s: &str, p: &str, o: Term) -> Triple {
    Triple {
        subject: iri(s),
        predicate: p.into(),
        object: o,
    }
}
fn prefix() -> Triple {
    triple("urn:a", "urn:label", lit(SECRET, "string"))
}
fn nt_prefix() -> String {
    format!("<urn:a> <urn:label> {SECRET:?} .\r\n")
}
fn json_prefix() -> serde_json::Value {
    serde_json::json!({"@id":"urn:a","urn:label":SECRET})
}

fn lexical(fmt: Format, n: usize) -> Vec<u8> {
    let values = [
        ("invalid", "unknown"),
        ("9223372036854775808", "integer"),
        ("0.001", "decimal"),
        ("2001-02-30T00:00:00Z", "dateTime"),
    ];
    if n == 6 {
        return vec![b' '; rdf::MAX_DOCUMENT + 1];
    }
    let p = if n == 4 { "urn:money" } else { "urn:number" };
    let (s, dt) = values
        .get(n.saturating_sub(2))
        .copied()
        .unwrap_or(("", "string"));
    if fmt == Format::JsonLd {
        let first = json_prefix();
        let second = match n {
            0 => "{".into(),
            1 => r#"{"@id":"urn:b","urn:label":"\uD800"}"#.into(),
            7 => serde_json::json!({"@id":"urn:b","urn:label":"z".repeat(65537)}).to_string(),
            _ => serde_json::json!({"@id":"urn:b", p:{"@value":s,"@type":format!("{XSD}{dt}")}})
                .to_string(),
        };
        return format!("[{first},{second}]").into_bytes();
    }
    let second = match n {
        0 => "<urn:b>".into(),
        1 => r#"<urn:b> <urn:label> "\uD800" ."#.into(),
        7 => format!("<urn:b> <urn:label> \"{}\" .", "z".repeat(65537)),
        _ => format!("<urn:b> <{p}> \"{s}\"^^<{XSD}{dt}> ."),
    };
    (nt_prefix() + &second).into_bytes()
}
fn host(fmt: Format, n: usize) -> Vec<u8> {
    let mut graph = vec![prefix()];
    match n {
        3 => graph.extend([
            triple("urn:x", rdf::RDF_TYPE, iri("urn:Class")),
            triple("urn:x", "urn:number", lit("1", "integer")),
            triple("urn:x", "urn:number", lit("2", "integer")),
        ]),
        4 => graph.push(triple("urn:x", "urn:managed", lit("1", "integer"))),
        5 => {
            let at = rdf::Span {
                start: 0,
                end: 1,
                line: 1,
                column: 1,
            };
            let asserted = profile::Assertion {
                triple: triple("urn:x", "urn:number", lit("2", "integer")),
                metadata: Some(profile::Metadata {
                    id: iri("urn:input"),
                    valid_start: 0,
                    valid_end: None,
                    confidence_bits: 0x3c00,
                    kind: FactKind::Stated,
                    reported_trust: TrustTier::ExternalUntrusted,
                    namespace: "test".into(),
                    source_commit: 1,
                    source: None,
                    policy_refs: vec![],
                    premises: vec![],
                }),
                span: at,
            };
            let mut fabricated = asserted.clone();
            fabricated.triple = triple("urn:never", "urn:number", lit("3", "integer"));
            let meta = fabricated.metadata.as_mut().unwrap();
            meta.id = iri("urn:fake");
            meta.kind = FactKind::Inferred;
            meta.premises = vec![iri("urn:input")];
            graph.extend(profile::encode(&[asserted, fabricated]).unwrap());
        }
        _ => {}
    }
    rdf::serialize(fmt, &graph).unwrap()
}
async fn run_case(
    fmt: Format,
    label: &str,
    input: Vec<u8>,
    semantic: Option<usize>,
    expected: &str,
) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path();
    let db = open(path).await;
    let schema_epoch = db.define_schema(&schema(), SchemaEpoch(0)).await.unwrap();
    let old = ctx(&db).await;
    let good = b"<urn:control> <urn:number> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .";
    let receipt = import_rdf(
        &db,
        &old,
        Format::NTriples,
        good,
        None,
        "control",
        &CallCancel::default(),
    )
    .await
    .unwrap();
    db.wait(receipt.commit, Duration::from_secs(10))
        .await
        .unwrap();
    let mut request = ctx(&db).await;
    let audit = privileged_audit(&db, &request.snapshot).await;
    assert_eq!(audit.1, receipt.commit);
    let before = export_rdf(&db, request.clone(), Format::NTriples, false)
        .await
        .unwrap();
    let mut key = "bad";
    match semantic {
        Some(0) => request.principal = "visitor".into(),
        Some(1) => request.snapshot.branch.tenant = TenantId(8),
        Some(2) => request.snapshot.branch.name = "other".into(),
        Some(6) => key = "control",
        Some(7) => request.snapshot.commit = schema_epoch,
        _ => {}
    }
    let err = import_rdf(
        &db,
        &request,
        fmt,
        &input,
        None,
        key,
        &CallCancel::default(),
    )
    .await
    .unwrap_err();
    let detail = w3c_error(err);
    assert_eq!(detail["code"], expected, "{fmt:?}/{label} {detail}");
    if label == "document-bytes" {
        assert_eq!(
            detail["span"],
            serde_json::json!({"start":rdf::MAX_DOCUMENT,"end":rdf::MAX_DOCUMENT+1,"line":1,"column":rdf::MAX_DOCUMENT+1})
        );
    }
    drop(db);
    let reopened = open(path).await;
    let now = ctx(&reopened).await;
    assert_eq!(now.snapshot.commit, receipt.commit);
    assert_eq!(privileged_audit(&reopened, &now.snapshot).await, audit);
    assert_eq!(
        export_rdf(&reopened, now.clone(), Format::NTriples, false)
            .await
            .unwrap(),
        before
    );
    let host = reopened.host();
    let storage = host.storage();
    assert_eq!(
        storage
            .lookup_text_id(reopened.branch(), SECRET)
            .await
            .unwrap(),
        None
    );
    let k = ActionReceiptKey {
        branch: reopened.branch().clone(),
        principal: "operator".into(),
        namespace: "test".into(),
        action: "import-rdf/v1".into(),
        key: "bad".into(),
    };
    assert!(
        storage
            .lookup_rdf_receipt(&k, [0; 32])
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        import_rdf(
            &reopened,
            &old,
            Format::NTriples,
            good,
            None,
            "control",
            &CallCancel::default()
        )
        .await
        .unwrap(),
        receipt
    );
    println!(
        "{fmt:?}/{label} restored_epoch={} entailed_watermark={} all_stored_rows={} recovery_digest={} rejected={} diagnostic={} leaked_terms=0 extra_facts=0 extra_receipts=0",
        now.snapshot.commit.0,
        audit.1.0,
        audit.0.len(),
        audit.2,
        expected,
        detail
    );
}

#[test]
fn twelve_positive_controls_and_three_forged_inferences() {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap().block_on(async {
        for fmt in FORMATS {
            let tmp = tempfile::tempdir().unwrap();
            let db = open(tmp.path()).await;
            db.define_schema(&schema(), SchemaEpoch(0)).await.unwrap();
            let c = CallCancel::default();
            let ordinary = [
                triple("urn:ordinary", "urn:number", lit("1", "integer")),
                triple("urn:ordinary", "urn:label", lit("ordinary long text value", "string")),
            ];
            let submit = |graph: &[Triple]| rdf::serialize(fmt, graph).unwrap();
            let first = import_rdf(&db,&ctx(&db).await,fmt,&submit(&ordinary),None,"normal",&c).await.unwrap();
            let boundary = [
                triple("urn:typed", rdf::RDF_TYPE, iri("urn:Class")),
                triple("urn:typed", "urn:number", lit("1","integer")),
            ];
            let second = import_rdf(&db,&ctx(&db).await,fmt,&submit(&boundary),None,"boundary",&c).await.unwrap();
            assert_eq!(second.commit.0,first.commit.0+1);
            let mut owner = ctx(&db).await;
            owner.policy_tags.insert("memory-slot-authority".into());
            let handle = db.host();
            let subject = ontobase_cli_sdk::wire::node_hex(NodeId::Entity(ontobase_id::EntityId::new(7, 19).unwrap()));
            use ontobase_cli_sdk::memory_api::{MemoryOperations, MemoryRequest};
            MemoryOperations::default().run(&handle,&owner,MemoryRequest::SlotTransition {
                subject,predicate:"00000004".into(),at_ns:"1".into(),value_hex:Some("108000000000000001".into()),key:"managed".into(),
            },&ActionControl::new(Duration::from_secs(10))).await.unwrap();
            let start = ctx(&db).await;
            assert_eq!(start.snapshot.commit.0,second.commit.0+1);
            let extra=submit(&[triple("urn:ordinary","urn:label",lit("second spelling outside slot","string"))]);
            let third=import_rdf(&db,&start,fmt,&extra,None,"outside",&c).await.unwrap();
            assert_eq!(third.commit.0,start.snapshot.commit.0+1);
            db.wait(third.commit,Duration::from_secs(10)).await.unwrap();
            let baseline = export_rdf(&db,ctx(&db).await,fmt,false).await.unwrap();
            drop(handle);
            drop(db);
            let restored=open(tmp.path()).await;
            assert_eq!(import_rdf(&restored,&start,fmt,&extra,None,"outside",&c).await.unwrap(),third);
            assert_eq!(ctx(&restored).await.snapshot.commit,third.commit);
            assert_eq!(export_rdf(&restored,ctx(&restored).await,fmt,false).await.unwrap(),baseline);
            println!("{fmt:?} positive=4 normal_multirow=ok shacl_exact_limit=ok managed_and_ordinary=ok original_receipt_after_reopen=ok");
            run_case(fmt,"forged-inferred-after-stated-prefix",host(fmt,5),None,"BindingError").await;
        }
    });
}

#[test]
fn fixed_52_rejections_leave_no_persisted_facts_or_staged_dictionary_entries() {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for fmt in FORMATS {
                for (n, (name, code)) in [
                    ("truncated", "SyntaxError"),
                    ("unicode", "SyntaxError"),
                    ("datatype", "InvalidLiteral"),
                    ("integer", "InvalidLiteral"),
                    ("decimal-scale", "BindingError"),
                    ("calendar", "InvalidLiteral"),
                    ("document-bytes", "BudgetExceeded"),
                    ("term-size", "BudgetExceeded"),
                ]
                .into_iter()
                .enumerate()
                {
                    run_case(fmt, name, lexical(fmt, n), None, code).await;
                }
                for (n, (name, code)) in [
                    ("privilege", "PermissionDenied"),
                    ("tenant", "PermissionDenied"),
                    ("branch", "PermissionDenied"),
                    ("shacl", "SHACLViolation"),
                    ("managed", "Unsupported"),
                    ("forged-proof", "BindingError"),
                    ("key", "IdempotencyConflict"),
                    ("stale-head", "Conflict"),
                ]
                .into_iter()
                .enumerate()
                {
                    run_case(fmt, name, host(fmt, n), Some(n), code).await;
                }
            }
            for (label, text, code) in [
                (
                    "remote",
                    r#"{"@context":"https://example.invalid/context"}"#.into(),
                    "UnsupportedFeature",
                ),
                (
                    "duplicate",
                    r#"{"@id":"urn:x","\u0040id":"urn:y"}"#.into(),
                    "SyntaxError",
                ),
                ("depth", "[".repeat(80) + &"]".repeat(80), "BudgetExceeded"),
                (
                    "keyword",
                    r#"{"@reverse":{"urn:x":{"@id":"urn:y"}}}"#.into(),
                    "UnsupportedFeature",
                ),
            ] {
                let payload = format!("[{},{text}]", json_prefix()).into_bytes();
                run_case(Format::JsonLd, label, payload, None, code).await;
            }
        });
}
