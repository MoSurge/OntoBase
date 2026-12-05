//! External Rust consumer of the shipped embedded API. The Java reader is a separate process.
use ontobase_cli_sdk::{Embedded, archive::lake_files};
use ontobase_id::{EncodedValue, EntityId, FactId, NodeId, PredId, TimestampNs};
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_traits::*;
use std::{path::Path, time::Duration};

fn node(value: u64) -> NodeId {
    NodeId::Entity(EntityId::new(1, value).unwrap())
}

async fn write(base: &Path) {
    let db = Embedded::open(&base.join("source"), TenantId(1), "main")
        .await
        .unwrap();
    let mut model = OntologyDefinition::new(1, 1);
    for pred in 1..=7 {
        model.tbox.predicates.insert(
            pred,
            Property {
                name: format!("p{pred}"),
                datatype: Datatype::Node,
                domain: None,
                range: None,
            },
        );
    }
    model.tbox.core_predicates = [5, 6, 7].into();
    db.define_schema(&model, SchemaEpoch(0)).await.unwrap();
    let mut changes = Vec::new();
    for (pred, count) in [(2_u32, 100_u64), (3, 4), (4, 5), (5, 1), (7, 1)] {
        for subject in 1..=count {
            let mut tags = PolicyTagSet::new();
            if pred == 7 {
                tags.insert("secret".into());
            }
            changes.push(FactChange {
                kind: ChangeKind::Insert,
                fact: FactRecord {
                    handle: FactHandle {
                        tenant: TenantId(1),
                        id: FactId::new(1, u64::from(pred) * 100 + subject).unwrap(),
                        kind: FactKind::Stated,
                        namespace: "ns".into(),
                        trust: TrustTier::UserDirect,
                        policy_tags: tags.into(),
                    },
                    subject: node(subject),
                    predicate: PredId::new(pred),
                    object: EncodedValue::node(node(10)),
                    valid: ValidInterval::new(TimestampNs(0), Some(TimestampNs(10))).unwrap(),
                    confidence: Confidence::ONE,
                    props_ref: None,
                },
            });
        }
    }
    db.write(
        WriteBatch {
            changes,
            properties: vec![],
        },
        Default::default(),
        None,
    )
    .await
    .unwrap();
    let host = db.host();
    for grant in [false, true] {
        let mut ctx = db.context("export-reader", "ns", None, None).await.unwrap();
        ctx.policy_tags.insert("lake-export".into());
        if grant {
            ctx.policy_tags.insert("schema-reader".into());
        }
        host.export_lake(&ctx, Default::default()).await.unwrap();
        let out = base.join(if grant { "schema" } else { "reader" });
        lake_files::export(
            &host,
            &ctx,
            &out,
            &ActionControl::new(Duration::from_secs(60)),
        )
        .await
        .unwrap();
    }
    println!(
        "published_domains=2 source_rows=111 visible_rows_per_domain=110 objects_per_domain=100"
    );
}

fn main() {
    let base = std::env::args_os().nth(1).expect("output directory");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(write(Path::new(&base)));
}
