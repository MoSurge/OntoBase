//! Trusted v0.2 adapter for capabilities unavailable on the public v0.2 wheel.
//! Compiled unchanged twice, using either the release tag or candidate libraries.
use ontobase_cli_sdk::{Embedded, language::Dialect};
use ontobase_id::EntityId;
use ontobase_segment::{
    Direction,
    graph::{GraphBudget, SnapshotGraph},
};
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, time::Duration};
const T: TenantId = TenantId(7);
fn node(i: u64) -> NodeId {
    NodeId::Entity(EntityId::new(T.0, i).unwrap())
}
fn row(id: u64, s: u64, p: u32, o: u64, secret: bool) -> FactChange {
    let tags = if secret {
        BTreeSet::from(["private".into()])
    } else {
        Default::default()
    };
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(T.0, id).unwrap(),
                tenant: T,
                kind: FactKind::Stated,
                namespace: "default".into(),
                trust: TrustTier::UserDirect,
                policy_tags: tags.into(),
            },
            subject: node(s),
            predicate: PredId::new(p),
            object: EncodedValue::node(node(o)),
            valid: ValidInterval::new(TimestampNs(0), Some(TimestampNs(9))).unwrap(),
            confidence: if id == 80 {
                Confidence::from_bits(0x3800).unwrap()
            } else {
                Confidence::ONE
            },
            props_ref: None,
        },
    }
}
async fn append(db: &LocalStorage, b: &BranchName, changes: Vec<FactChange>) -> CommitEpoch {
    let v = db.branch_version(b).await.unwrap();
    db.apply_batch(
        WriteBatch {
            changes,
            properties: vec![],
        },
        WriteOptions {
            branch: b.clone(),
            expected_head: Some(v.head),
        },
    )
    .await
    .unwrap()
}
fn lake_values(path: &Path) -> Value {
    use arrow_array::{Array, BinaryArray, Int64Array, StructArray};
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    use parquet_variant::Variant;
    let input = std::fs::File::open(path).unwrap();
    let mut records = Vec::new();
    for batch in ParquetRecordBatchReaderBuilder::try_new(input)
        .unwrap()
        .build()
        .unwrap()
    {
        let batch = batch.unwrap();
        let column = |name: &str| batch.column_by_name(name).unwrap();
        let flat = column("object")
            .as_any()
            .downcast_ref::<StructArray>()
            .unwrap();
        let child = |key: &str| {
            flat.column_by_name(key)
                .unwrap()
                .as_any()
                .downcast_ref::<BinaryArray>()
                .unwrap()
        };
        let start = column("valid_start")
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        let end = column("valid_end")
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        let (metadata, value) = (child("metadata"), child("value"));
        for row in 0..batch.num_rows() {
            let v = Variant::try_new(metadata.value(row), value.value(row)).unwrap();
            records.push(json!({"value":format!("{v:?}"),"start":start.value(row),
                "end":end.is_valid(row).then(||end.value(row))}));
        }
    }
    json!(records)
}
async fn run(path: &Path, mode: &str, epoch: Option<CommitEpoch>, ticket: Option<&str>) -> Value {
    let graph = GraphBudget {
        max_nodes: 20000,
        max_edges: 100000,
        max_segments: 8,
    };
    if mode == "lake-values" {
        return lake_values(path);
    }
    if matches!(mode, "seed" | "withdraw" | "compact") {
        let db = LocalStorage::open(path, []).unwrap();
        let b = db.ensure_main(T).unwrap();
        match mode {
            "seed" => {
                let e = append(
                    &db,
                    &b,
                    vec![
                        row(80, 70, 31, 71, false),
                        row(81, 71, 31, 2, false),
                        row(82, 70, 31, 2, true),
                        row(83, 72, 34, 71, false),
                        row(84, 73, 35, 74, false),
                        row(85, 73, 35, 75, false),
                    ],
                )
                .await;
                let fork = BranchName {
                    tenant: T,
                    name: "audit-fork".into(),
                };
                db.create_branch(&b, &fork).await.unwrap();
                let f = append(&db, &fork, vec![row(86, 90, 31, 91, false)]).await;
                return json!({"root_epoch":e.0,"fork_epoch":f.0});
            }
            "compact" => {
                return json!(
                    db.compact(&b, Default::default())
                        .await
                        .unwrap()
                        .snapshot
                        .commit
                        .0
                );
            }
            "withdraw" => {
                let mut edit = row(82, 70, 31, 2, true);
                edit.kind = ChangeKind::Retract;
                return json!(append(&db, &b, vec![edit]).await.0);
            }
            _ => unreachable!(),
        }
    }
    let db = Embedded::open(path, T, "main").await.unwrap();
    let host = db.host();
    let e = epoch.unwrap();
    if mode == "resume" {
        let requester = db
            .context("operator", "default", Some(e), Some(TimestampNs(10)))
            .await
            .unwrap();
        let officer = db
            .context("officer", "default", Some(e), Some(TimestampNs(10)))
            .await
            .unwrap();
        let approved = db
            .approval_authority()
            .attest(ticket.unwrap().into(), officer);
        assert!(matches!(
            host.resume_approved(
                &approved,
                &requester,
                ActionControl::new(Duration::from_secs(2))
            )
            .await,
            Err(Error::PermissionDenied)
        ));
        assert_eq!(
            host.catalog()
                .branch_version(db.branch())
                .await
                .unwrap()
                .head,
            e
        );
        return json!({"trusted_resume":"PermissionDenied","head":e.0});
    }
    if mode == "managed-slots" {
        let view = db
            .context("operator", "default", Some(e), None)
            .await
            .unwrap();
        use futures_util::TryStreamExt;
        use std::ops::Bound;
        let rows = host
            .storage()
            .scan_spo(
                SpoRange {
                    start: Bound::Unbounded,
                    end: Bound::Unbounded,
                },
                view.snapshot,
            )
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        let slots:Vec<_>=rows.into_iter().map(|r|r.fact).filter(|r| r.subject==node(2)&&r.predicate==PredId::new(30)).map(|r|json!({
            "start":r.valid.start().0,"end":r.valid.end().map(|t|t.0),"id":u64::from_be_bytes(r.handle.id.to_be_bytes())
        })).collect();
        return json!(slots);
    }
    let mut reports = Vec::new();
    for at in [1, 9] {
        for private in [false, true] {
            let mut ctx = db
                .context("reader", "default", Some(e), Some(TimestampNs(at)))
                .await
                .unwrap();
            if private {
                ctx.policy_tags.insert("private".into());
            }
            let snapshot = host
                .catalog()
                .read_manifest(db.branch(), Some(e))
                .await
                .unwrap();
            let snap = SnapshotGraph::open_manifest(
                host.storage(),
                &snapshot,
                ctx.snapshot.clone(),
                graph,
            )
            .await
            .unwrap();
            let neighbors = snap
                .authorized_neighbors(node(70), Direction::Out, &ctx, host.security())
                .await
                .unwrap();
            let pgq = db
                .query(
                    ctx.clone(),
                    Dialect::Pgq,
                    "SELECT a, b FROM GRAPH_TABLE(g MATCH (a)-[:related]->(b) COLUMNS(a, b))",
                    &Default::default(),
                )
                .await
                .unwrap();
            let gql = db
                .query(
                    ctx.clone(),
                    Dialect::Gql,
                    "MATCH (a)-[:related]->(b) RETURN a, b",
                    &Default::default(),
                )
                .await
                .unwrap();
            assert_eq!(pgq, gql);
            let proof = host
                .reasoner()
                .explain_reasoning(
                    &ctx,
                    ReasoningTriple {
                        subject: node(70),
                        predicate: PredId::new(31),
                        object: EncodedValue::node(node(3)),
                    },
                    Default::default(),
                    host.security(),
                )
                .await
                .unwrap();
            let score = proof.as_ref().map(|p| {
                json!([
                    p.result.scores.viterbi.numerator_le,
                    p.result.scores.viterbi.fractional_bits
                ])
            });
            let paths = proof.map(|p| {
                p.result
                    .proofs
                    .into_iter()
                    .map(|p| {
                        p.leaves
                            .into_iter()
                            .map(|f| u64::from_be_bytes(f.to_be_bytes()))
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            });
            let conflicts = host
                .reasoner()
                .conflicts(&ctx, host.security())
                .await
                .unwrap();
            let aliases = host
                .reasoner()
                .alias_facts(&ctx, node(72), host.security())
                .await
                .unwrap();
            reports.push(json!({"at":at,"private":private,"pgq_gql":pgq,"score":score,"proof_leaves":paths,
                "aliases":aliases.iter().map(|a|format!("{a:?}")).collect::<Vec<_>>(),"conflicts":format!("{conflicts:?}"),
                "neighbor_ids":neighbors.iter().map(|f|u64::from_be_bytes(f.handle.id.to_be_bytes())).collect::<Vec<_>>(),
                "watermark":db.wait(e,Duration::from_secs(30)).await.unwrap().0}));
        }
    }
    json!(reports)
}
fn main() {
    let args: Vec<_> = std::env::args().collect();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let output = rt.block_on(run(
        Path::new(&args[2]),
        &args[1],
        args.get(3).map(|s| CommitEpoch(s.parse().unwrap())),
        args.get(4).map(String::as_str),
    ));
    println!("{output}");
}
