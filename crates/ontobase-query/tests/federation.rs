use std::sync::Arc;

use arrow::{
    array::{Int64Array, RecordBatch, StringArray},
    datatypes::{DataType, TimeUnit},
};
use datafusion_catalog::TableProvider;
use datafusion_execution::TaskContext;
use futures_util::TryStreamExt;
use ontobase_query::federation::{
    FederatedBatch, FederationRegistry, GovernedTable, RowEvidence, arrow_schema,
};
use ontobase_traits::*;

struct Resolver(TableHandle);

#[async_trait]
impl FederationProvider for Resolver {
    async fn resolve_table_provider(&self, _: &VirtualMappingId) -> Result<TableHandle> {
        Ok(self.0.clone())
    }
}

#[derive(Default)]
struct Policy {
    malformed: bool,
}

#[async_trait]
impl SecurityEvaluator for Policy {
    async fn historical_grants(
        &self,
        auth: &AuthContext,
        facts: &[FactHandle],
    ) -> Result<HistoryGrants> {
        HistoryGrants::time_invariant(&self.filter_facts(auth, facts).await?, facts.len())
    }
    async fn filter_facts(
        &self,
        auth: &AuthContext,
        facts: &[FactHandle],
    ) -> Result<RoaringBitmap> {
        if self.malformed {
            return Ok([facts.len() as u32].into_iter().collect());
        }
        Ok(facts
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                f.namespace == auth.namespace
                    && f.tenant == auth.snapshot.branch.tenant
                    && f.policy_tags.is_subset(&auth.policy_tags)
            })
            .map(|(i, _)| i as u32)
            .collect())
    }
    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Err(Error::PermissionDenied)
    }
}

fn column(name: &str, value_type: ValueType) -> ColumnMeta {
    ColumnMeta {
        name: name.into(),
        value_type,
        nullable: false,
    }
}

fn fixture() -> (SemanticSnapshot, AuthContext, TableHandle) {
    let branch = BranchName {
        tenant: TenantId(3),
        name: "main".into(),
    };
    let manifest = SemanticSnapshot {
        branch: branch.clone(),
        commit: CommitEpoch(9),
        schema: SchemaEpoch(7),
        segment_checkpoint: CommitEpoch(0),
        segments: Arc::from([]),
        lake: None,
    };
    let auth = AuthContext {
        snapshot: SnapshotView {
            branch,
            commit: manifest.commit,
            valid_at: Some(TimestampNs(10)),
        },
        namespace: "business".into(),
        principal: "reader".into(),
        policy_tags: PolicyTagSet::new(),
    };
    let handle = TableHandle {
        mapping: VirtualMappingId("offers".into()),
        provider: "arrow".into(),
        resource: "regional".into(),
        columns: Arc::from([
            column("id", ValueType::Int64),
            column("name", ValueType::Utf8),
        ]),
    };
    (manifest, auth, handle)
}

fn batch(handle: &TableHandle) -> FederatedBatch {
    let batch = RecordBatch::try_new(
        arrow_schema(handle).unwrap(),
        vec![
            Arc::new(Int64Array::from(vec![1, 2, 3, 4, 5])),
            Arc::new(StringArray::from(vec![
                "secret", "expired", "public", "future", "other-ns",
            ])),
        ],
    )
    .unwrap();
    let evidence = (1..=5)
        .map(|id| {
            let valid = match id {
                2 => ValidInterval::new(TimestampNs(5), Some(TimestampNs(10))),
                4 => ValidInterval::new(TimestampNs(11), None),
                _ => ValidInterval::new(TimestampNs(10), None),
            }
            .unwrap();
            RowEvidence {
                fact: FactHandle {
                    id: FactId::new(3, id).unwrap(),
                    tenant: TenantId(3),
                    namespace: if id == 5 {
                        "private".into()
                    } else {
                        "business".into()
                    },
                    kind: FactKind::Stated,
                    trust: TrustTier::ExternalUntrusted,
                    policy_tags: Arc::new(if id == 1 {
                        ["secret".into()].into_iter().collect()
                    } else {
                        PolicyTagSet::new()
                    }),
                },
                valid,
            }
        })
        .collect();
    FederatedBatch { batch, evidence }
}

async fn scan(
    table: &GovernedTable,
    projection: Vec<usize>,
    limit: Option<usize>,
) -> datafusion_common::Result<Vec<RecordBatch>> {
    let plan = table.scan_plan(Some(&projection), limit)?;
    plan.execute(0, Arc::new(TaskContext::default()))?
        .try_collect()
        .await
}

#[test]
fn datafusion_scan_checks_business_time_and_policy_before_limit_projection_and_count() {
    futures_executor::block_on(async {
        let (manifest, mut auth, handle) = fixture();
        let mut registry = FederationRegistry::default();
        registry
            .register(&manifest, handle.clone(), vec![batch(&handle)])
            .unwrap();
        let security = Arc::new(Policy::default());
        let resolver = Resolver(handle.clone());
        let table = registry
            .resolve(
                &resolver,
                security.clone(),
                &manifest,
                &auth,
                &handle.mapping,
            )
            .await
            .unwrap();
        let provider: Arc<dyn TableProvider> = table.clone();
        assert_eq!(provider.schema(), arrow_schema(&handle).unwrap());
        let rows = scan(&table, vec![1], Some(1)).await.unwrap();
        assert_eq!(rows.len(), 1);
        let names = rows[0]
            .column(0)
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap();
        assert_eq!(names.iter().collect::<Vec<_>>(), [Some("public")]);
        assert_eq!(names.value_data(), b"public");
        let counts = scan(&table, vec![], None).await.unwrap();
        assert_eq!((counts[0].num_columns(), counts[0].num_rows()), (0, 1));
        let mut cardinality = handle.clone();
        cardinality.mapping = VirtualMappingId("cardinality".into());
        cardinality.columns = Arc::from([]);
        let mut input = batch(&handle);
        input.batch = input.batch.project(&[]).unwrap();
        registry
            .register(&manifest, cardinality.clone(), vec![input])
            .unwrap();
        let empty_schema = registry
            .resolve(
                &Resolver(cardinality.clone()),
                security.clone(),
                &manifest,
                &auth,
                &cardinality.mapping,
            )
            .await
            .unwrap();
        assert_eq!(
            scan(&empty_schema, vec![], None).await.unwrap()[0].num_rows(),
            1
        );

        auth.snapshot.valid_at = None;
        auth.policy_tags.insert("secret".into());
        let all = registry
            .resolve(&resolver, security, &manifest, &auth, &handle.mapping)
            .await
            .unwrap();
        let rows = scan(&all, vec![0], None).await.unwrap();
        let ids = rows[0]
            .column(0)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        assert_eq!(ids.values().as_ref(), &[1, 2, 3, 4]);
        assert_eq!(scan(&table, vec![0], None).await.unwrap()[0].num_rows(), 1);
    });
}

#[test]
fn registration_and_binding_fail_closed_on_untrusted_scope_schema_or_evidence() {
    futures_executor::block_on(async {
        let (manifest, auth, handle) = fixture();
        let mut registry = FederationRegistry::default();
        let mut invalid_batch = batch(&handle);
        invalid_batch.evidence.pop();
        assert!(
            registry
                .register(&manifest, handle.clone(), vec![invalid_batch])
                .is_err()
        );
        let mut invalid_batch = batch(&handle);
        invalid_batch.evidence[0].fact.tenant = TenantId(13);
        assert!(
            registry
                .register(&manifest, handle.clone(), vec![invalid_batch])
                .is_err()
        );
        let mut invalid_batch = batch(&handle);
        invalid_batch.evidence[0].fact.kind = FactKind::Inferred;
        assert!(
            registry
                .register(&manifest, handle.clone(), vec![invalid_batch])
                .is_err()
        );
        registry
            .register(&manifest, handle.clone(), vec![batch(&handle)])
            .unwrap();
        assert!(
            registry
                .register(&manifest, handle.clone(), vec![])
                .is_err()
        );
        let resolver = Resolver(handle.clone());
        let policy = Arc::new(Policy::default());
        for case in 0..5 {
            let mut pin = manifest.clone();
            let mut ctx = auth.clone();
            match case {
                0 => ctx.snapshot.commit = CommitEpoch(10),
                1 => {
                    pin.commit = CommitEpoch(8);
                    ctx.snapshot.commit = pin.commit;
                }
                2 => pin.schema = SchemaEpoch(6),
                3 => {
                    pin.branch.tenant = TenantId(4);
                    ctx.snapshot.branch = pin.branch.clone();
                }
                _ => {
                    pin.branch.name = "preview".into();
                    ctx.snapshot.branch = pin.branch.clone();
                }
            }
            assert!(matches!(
                registry
                    .resolve(&resolver, policy.clone(), &pin, &ctx, &handle.mapping)
                    .await,
                Err(Error::PermissionDenied)
            ));
        }
        for case in 0..4 {
            let mut swapped = handle.clone();
            match case {
                0 => swapped.provider = "other-adapter".into(),
                1 => swapped.resource = "private".into(),
                2 => swapped.mapping = VirtualMappingId("private".into()),
                _ => swapped.columns = Arc::from([column("id", ValueType::Float64)]),
            }
            assert!(matches!(
                registry
                    .resolve(
                        &Resolver(swapped),
                        policy.clone(),
                        &manifest,
                        &auth,
                        &handle.mapping
                    )
                    .await,
                Err(Error::PermissionDenied)
            ));
        }
        let table = registry
            .resolve(
                &resolver,
                Arc::new(Policy { malformed: true }),
                &manifest,
                &auth,
                &handle.mapping,
            )
            .await
            .unwrap();
        assert!(scan(&table, vec![1], None).await.is_err());
    });
}

#[test]
fn schema_preserves_type_width_scale_timestamp_unit_order_and_nullability() {
    let (_, _, mut h) = fixture();
    let scale = DecimalScale::new(37).unwrap();
    h.columns = Arc::from([
        column("node", ValueType::Node),
        column("i", ValueType::Int64),
        column("f", ValueType::Float64),
        column("t", ValueType::TimestampNs),
        column("d", ValueType::Decimal128 { scale }),
        column("b", ValueType::Bool),
        ColumnMeta {
            name: "s".into(),
            value_type: ValueType::Utf8,
            nullable: true,
        },
    ]);
    let s = arrow_schema(&h).unwrap();
    let types: Vec<_> = s
        .fields
        .iter()
        .map(|f| (f.data_type().clone(), f.is_nullable()))
        .collect();
    assert_eq!(
        types,
        [
            (DataType::UInt64, false),
            (DataType::Int64, false),
            (DataType::Float64, false),
            (DataType::Timestamp(TimeUnit::Nanosecond, None), false),
            (DataType::Decimal128(38, 37), false),
            (DataType::Boolean, false),
            (DataType::Utf8, true),
        ]
    );
    h.columns = Arc::from([column("x", ValueType::Utf8), column("x", ValueType::Bool)]);
    assert!(arrow_schema(&h).is_err());
}

#[test]
fn history_scans_apply_limits_to_certified_slices_and_require_support_for_empty_sources() {
    use ontobase_query::federation::{HISTORY_END, HISTORY_START};
    struct Split;
    #[async_trait]
    impl SecurityEvaluator for Split {
        async fn historical_grants(
            &self,
            ctx: &AuthContext,
            facts: &[FactHandle],
        ) -> Result<HistoryGrants> {
            assert!(ctx.snapshot.valid_at.is_none());
            let spans = [(14, 18), (11, 12), (15, 18)]
                .map(|(s, e)| ValidInterval::new(TimestampNs(s), Some(TimestampNs(e))).unwrap());
            Ok(HistoryGrants::new(
                facts
                    .iter()
                    .map(|f| {
                        if f.id.sequence() == 3 {
                            spans.to_vec()
                        } else {
                            vec![]
                        }
                    })
                    .collect(),
            ))
        }
        async fn filter_facts(&self, _: &AuthContext, _: &[FactHandle]) -> Result<RoaringBitmap> {
            panic!("history must not sample a point grant")
        }
        async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
            Err(Error::PermissionDenied)
        }
    }
    struct PointOnly;
    #[async_trait]
    impl SecurityEvaluator for PointOnly {
        async fn filter_facts(&self, _: &AuthContext, _: &[FactHandle]) -> Result<RoaringBitmap> {
            Ok(Default::default())
        }
        async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
            Err(Error::PermissionDenied)
        }
    }
    futures_executor::block_on(async {
        let (manifest, mut auth, handle) = fixture();
        auth.snapshot.valid_at = None;
        let mut registry = FederationRegistry::default();
        let empty = TableHandle {
            mapping: VirtualMappingId("empty".into()),
            ..handle.clone()
        };
        registry.register(&manifest, empty.clone(), vec![]).unwrap();
        let empty_resolver = Resolver(empty.clone());
        assert!(matches!(
            registry
                .resolve(
                    &empty_resolver,
                    Arc::new(PointOnly),
                    &manifest,
                    &auth,
                    &empty.mapping
                )
                .await,
            Err(Error::Unsupported { .. })
        ));
        let rows = registry
            .resolve(
                &empty_resolver,
                Arc::new(Split),
                &manifest,
                &auth,
                &empty.mapping,
            )
            .await
            .unwrap();
        assert!(scan(&rows, vec![], Some(1)).await.unwrap().is_empty());
        let reserved = TableHandle {
            mapping: VirtualMappingId("ambiguous".into()),
            columns: Arc::from([column(HISTORY_END, ValueType::Int64)]),
            ..handle.clone()
        };
        registry
            .register(&manifest, reserved.clone(), vec![])
            .unwrap();
        assert!(matches!(
            registry
                .resolve(
                    &Resolver(reserved.clone()),
                    Arc::new(Split),
                    &manifest,
                    &auth,
                    &reserved.mapping
                )
                .await,
            Err(Error::InvalidInput { .. })
        ));
        registry
            .register(&manifest, handle.clone(), vec![batch(&handle)])
            .unwrap();
        let rows = registry
            .resolve(
                &Resolver(handle.clone()),
                Arc::new(Split),
                &manifest,
                &auth,
                &handle.mapping,
            )
            .await
            .unwrap();
        let count =
            |batches: Vec<RecordBatch>| batches.iter().map(RecordBatch::num_rows).sum::<usize>();
        assert_eq!(count(scan(&rows, vec![], None).await.unwrap()), 2);
        assert_eq!(count(scan(&rows, vec![], Some(0)).await.unwrap()), 0);
        let limited = scan(&rows, vec![0, 2, 3], Some(1)).await.unwrap();
        assert_eq!(limited.len(), 1);
        for (name, expected) in [("id", 3), (HISTORY_START, 11), (HISTORY_END, 12)] {
            let values = limited[0][name]
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap();
            assert_eq!(values.values().as_ref(), &[expected]);
        }
    });
}
