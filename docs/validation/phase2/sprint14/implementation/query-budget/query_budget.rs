use arrow::array::{Array, BinaryArray, Int64Array};
use futures_util::TryStreamExt;
use ontobase_cli_sdk::Embedded;
use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_query::{
    QueryRelation,
    join::JoinOptions,
    planner::{Pattern, Slot, Template},
};
use ontobase_traits::*;
use std::error::Error as StdError;

type Outcome<T> = std::result::Result<T, Box<dyn StdError>>;

async fn observations(extra_public_rows: u64) -> Outcome<Vec<(usize, String)>> {
    let directory = tempfile::tempdir()?;
    let tenant = TenantId(41);
    let db = Embedded::open(directory.path(), tenant, "main").await?;
    let mut definition = OntologyDefinition::new(1, 99);
    for (id, name) in [(2, "asked"), (3, "other_public")] {
        definition.tbox.predicates.insert(
            id,
            Property {
                name: name.to_owned(),
                datatype: Datatype::Int64,
                domain: None,
                range: None,
            },
        );
    }
    db.define_schema(&definition, SchemaEpoch(0)).await?;
    let mut rows = Vec::new();
    for index in 0..=extra_public_rows {
        rows.push(FactChange {
            kind: ChangeKind::Insert,
            fact: FactRecord {
                handle: FactHandle {
                    id: FactId::new(tenant.0, index + 1)?,
                    tenant,
                    namespace: "default".into(),
                    kind: FactKind::Stated,
                    trust: TrustTier::UserDirect,
                    policy_tags: Default::default(),
                },
                subject: NodeId::Entity(EntityId::new(tenant.0, index + 1)?),
                predicate: PredId::new(if index == 0 { 2 } else { 3 }),
                object: EncodedValue::int64(7),
                valid: ValidInterval::new(TimestampNs(0), Some(TimestampNs(10)))?,
                props_ref: None,
                confidence: Confidence::ONE,
            },
        });
    }
    let epoch = db
        .write(
            WriteBatch {
                changes: rows,
                ..Default::default()
            },
            MediaBatch::default(),
            None,
        )
        .await?;
    let mut out = Vec::new();
    let template = Template::new(vec![Pattern {
        subject: Slot::Var(0),
        predicate: PredId::new(2),
        object: Slot::Var(1),
    }])?;
    for at in [Some(TimestampNs(3)), None] {
        let ctx = db.context("reader", "default", Some(epoch), at).await?;
        let session = db.session(ctx).await?;
        let plan = session.prepare(&template, &[1])?;
        for limit in [32, 16_384] {
            let stream = session.execute(
                &plan,
                &[],
                QueryRelation::Ontology,
                JoinOptions {
                    max_visits: limit,
                    ..Default::default()
                },
            )?;
            let outcome = match stream.try_collect::<Vec<_>>().await {
                Ok(batches) => {
                    let row_count = batches.iter().map(|batch| batch.num_rows()).sum::<usize>();
                    assert_eq!(row_count, 1);
                    let batch = batches
                        .iter()
                        .find(|batch| batch.num_rows() > 0)
                        .ok_or("missing row")?;
                    let values = |name: &str| -> Outcome<&[u8]> {
                        Ok(batch[name]
                            .as_any()
                            .downcast_ref::<BinaryArray>()
                            .ok_or("binary column")?
                            .value(0))
                    };
                    assert_eq!(values("v0")?, EntityId::new(tenant.0, 1)?.to_be_bytes());
                    assert_eq!(values("v1")?, EncodedValue::int64(7).as_bytes());
                    let start = batch["valid_start_ns"]
                        .as_any()
                        .downcast_ref::<Int64Array>()
                        .ok_or("start column")?
                        .value(0);
                    let end = batch["valid_end_ns"]
                        .as_any()
                        .downcast_ref::<Int64Array>()
                        .ok_or("end column")?;
                    assert!(!end.is_null(0));
                    assert_eq!(
                        (start, end.value(0)),
                        if at.is_some() { (3, 4) } else { (0, 10) }
                    );
                    format!(
                        "rows={row_count} value=7 interval=[{start},{})",
                        end.value(0)
                    )
                }
                Err(error) => format!("error={error}"),
            };
            println!(
                "other_public={extra_public_rows} epoch={} at={at:?} visits={limit} {outcome}",
                epoch.0
            );
            out.push((limit, outcome));
        }
    }
    Ok(out)
}

#[test]
fn unrelated_public_rows_and_query_work_budget() -> Outcome<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let small = observations(0).await?;
            let large = observations(128).await?;
            for index in [0, 2] {
                assert!(small[index].1.starts_with("rows=1"));
                assert!(large[index].1.starts_with("error="));
                assert_eq!(small[index + 1], large[index + 1]);
                assert!(large[index + 1].1.starts_with("rows=1"));
            }
            Ok(())
        })
}
