use super::*;
use std::{path::Path, process::Command};

const ROOT: &str = "ONTOBASE_TEST_RDF_IMPORT_DIRECTORY";
const FORMAT: &str = "ONTOBASE_TEST_RDF_IMPORT_FORMAT";
const CUT: &str = "ONTOBASE_TEST_WAL_CUT";
const TEST: &str =
    "interop::import::crash_tests::three_formats_recover_before_and_after_first_member_commit";
const LABEL: &str = "original RDF dictionary value across a crash";
const RETRY: &str = "rdf-crash-receipt";

/// Stop the test executable at the storage contract. The backend separately
/// injects these same cuts immediately on either side of its WAL SyncAll.
pub(super) fn interrupt(point: &str) {
    if std::env::var_os(ROOT).is_some() && std::env::var(CUT).as_deref() == Ok(point) {
        std::process::exit(if point == "before" { 71 } else { 72 });
    }
}
async fn db(path: &Path) -> Embedded {
    Embedded::open(path, TenantId(7), "main").await.unwrap()
}
async fn ctx(db: &Embedded) -> AuthContext {
    db.context("operator", "default", None, None).await.unwrap()
}
fn document(format: Format) -> Vec<u8> {
    rdf::serialize(
        format,
        &["urn:r2:a", "urn:r2:b"].map(|s| Triple {
            subject: Term::Iri(s.into()),
            predicate: "urn:r2:label".into(),
            object: Term::Literal {
                lexical: LABEL.into(),
                datatype: format!("{}string", rdf::XSD),
            },
        }),
    )
    .unwrap()
}
async fn case(format: &str, cut: &str, code: i32) {
    let dir = tempfile::tempdir().unwrap();
    let e = {
        let db = db(dir.path()).await;
        let mut model = OntologyDefinition::new(1, 1);
        model.tbox.predicates.insert(
            2,
            ontobase_metamodel::Property {
                name: "urn:r2:label".into(),
                datatype: Datatype::Utf8,
                domain: None,
                range: None,
            },
        );
        db.define_schema(&model, SchemaEpoch(0)).await.unwrap()
    };
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(ROOT, dir.path())
        .env(FORMAT, format)
        .env(CUT, cut)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let db = db(dir.path()).await;
    let auth = ctx(&db).await;
    let published = cut == "after";
    let expected = CommitEpoch(e.0 + u64::from(published));
    assert_eq!(auth.snapshot.commit, expected);
    let fmt = format.parse().unwrap();
    let input = document(fmt);
    let key = ActionReceiptKey {
        branch: auth.snapshot.branch.clone(),
        principal: auth.principal.clone(),
        namespace: auth.namespace.clone(),
        action: "import-rdf/v1".into(),
        key: RETRY.into(),
    };
    let digest = request_hash(&auth, fmt, &input, None, RETRY);
    let host = db.host();
    let store = host.storage();
    let saved = store.lookup_rdf_receipt(&key, digest).await.unwrap();
    assert_eq!(
        saved.as_ref().map(|r| r.commit),
        published.then_some(expected)
    );
    assert_eq!(
        store
            .lookup_text_id(db.branch(), LABEL)
            .await
            .unwrap()
            .is_some(),
        published
    );
    let journal = store
        .next_rdf_stated_commit(db.branch(), Some(e), expected)
        .await
        .unwrap();
    assert_eq!(
        journal.as_ref().map(|s| (s.native.epoch, s.members.len())),
        published.then_some((expected, 2))
    );
    if let Some(batch) = journal {
        let ids = batch
            .members
            .iter()
            .map(|c| c.change.fact.handle.id)
            .collect::<Vec<_>>();
        let found = store.rdf_members(&auth.snapshot, &ids).await.unwrap();
        for (f, m) in found.iter().zip(batch.members) {
            let f = f.as_ref().unwrap();
            assert_eq!(f.terms, m.terms);
            assert_eq!(f.change.fact.handle.trust, TrustTier::ExternalUntrusted);
            assert!(std::str::from_utf8(&f.terms).unwrap().contains(LABEL));
        }
    }
    let water = store
        .entailed_checkpoint(db.branch(), None)
        .await
        .unwrap()
        .unwrap()
        .epoch;
    assert_eq!(water, expected);
    let reply = import_rdf(&db, &auth, fmt, &input, None, RETRY, &CallCancel::default())
        .await
        .unwrap();
    let again = import_rdf(&db, &auth, fmt, &input, None, RETRY, &CallCancel::default())
        .await
        .unwrap();
    assert_eq!(reply, again);
    if let Some(saved) = saved {
        assert_eq!(saved, reply);
    }
    assert_eq!(reply.commit, CommitEpoch(e.0 + 1));
    assert_eq!(ctx(&db).await.snapshot.commit, reply.commit);
    eprintln!(
        "format={format} cut={cut} child_exit={code} recovered={} dictionary={} members={} watermark={} replay={} duplicate_effects=0",
        expected.0,
        published,
        if published { 2 } else { 0 },
        water.0,
        reply.commit.0
    );
}

#[test]
fn three_formats_recover_before_and_after_first_member_commit() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            if let Some(root) = std::env::var_os(ROOT) {
                let db = db(Path::new(&root)).await;
                let fmt = std::env::var(FORMAT).unwrap().parse().unwrap();
                import_rdf(
                    &db,
                    &ctx(&db).await,
                    fmt,
                    &document(fmt),
                    None,
                    RETRY,
                    &CallCancel::default(),
                )
                .await
                .unwrap();
                panic!("RDF process did not stop at its requested cut");
            }
            for format in ["nt", "ttl", "jsonld"] {
                for (stage, exit) in [("before", 71), ("after", 72)] {
                    case(format, stage, exit).await;
                }
            }
        });
}
