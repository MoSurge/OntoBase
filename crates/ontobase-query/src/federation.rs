//! Bind a native federation descriptor to an immutable Arrow source at a session snapshot.

use arrow::{
    array::{Int64Array, RecordBatch, UInt32Array},
    compute::take_record_batch,
    datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit},
};
use datafusion_catalog::{Session, TableProvider};
use datafusion_common::{DataFusionError, Result as DfResult};
use datafusion_execution::TaskContext;
use datafusion_expr::{Expr, TableType};
use datafusion_physical_plan::{
    ExecutionPlan, SendableRecordBatchStream,
    stream::RecordBatchStreamAdapter,
    streaming::{PartitionStream, StreamingTableExec},
};
use futures_util::stream;
use ontobase_traits::{
    AuthContext, BranchName, CommitEpoch, Error, FactHandle, FactKind, FederationProvider, Result,
    SchemaEpoch, SecurityEvaluator, SemanticSnapshot, TableHandle, ValidInterval, ValueType,
    VirtualMappingId, async_trait,
};
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    fmt,
    sync::Arc,
};

/// Authorized half-open business-time window, present in all-history scans.
pub const HISTORY_START: &str = "__ontobase_valid_start_ns";
pub const HISTORY_END: &str = "__ontobase_valid_end_ns";

/// The trusted adapter associates each row with its governing source fact.
pub struct RowEvidence {
    pub fact: FactHandle,
    pub valid: ValidInterval,
}

pub struct FederatedBatch {
    pub batch: RecordBatch,
    pub evidence: Vec<RowEvidence>,
}

fn invalid(reason: &str) -> Error {
    Error::InvalidInput {
        field: "federation",
        reason: reason.into(),
    }
}

/// Canonical Arrow field order, decimal precision/scale and timestamp unit.
pub fn arrow_schema(handle: &TableHandle) -> Result<SchemaRef> {
    let mut names = HashSet::new();
    let mut fields = Vec::with_capacity(handle.columns.len());
    for column in handle.columns.iter() {
        if column.name.is_empty() || !names.insert(column.name.as_ref()) {
            return Err(invalid("column names must be nonempty and unique"));
        }
        let ty = match column.value_type {
            ValueType::Node => DataType::UInt64,
            ValueType::Int64 => DataType::Int64,
            ValueType::Float64 => DataType::Float64,
            ValueType::TimestampNs => DataType::Timestamp(TimeUnit::Nanosecond, None),
            ValueType::Decimal128 { scale } => DataType::Decimal128(38, scale.get() as i8),
            ValueType::Bool => DataType::Boolean,
            ValueType::Utf8 => DataType::Utf8,
            _ => return Err(invalid("unsupported column type")),
        };
        fields.push(Field::new(column.name.as_ref(), ty, column.nullable));
    }
    Ok(Arc::new(Schema::new(fields)))
}

#[derive(Eq, Hash, PartialEq)]
struct SourceKey(BranchName, CommitEpoch, SchemaEpoch, VirtualMappingId);

impl SourceKey {
    fn new(manifest: &SemanticSnapshot, mapping: &VirtualMappingId) -> Self {
        Self(
            manifest.branch.clone(),
            manifest.commit,
            manifest.schema,
            mapping.clone(),
        )
    }
}

struct ArrowSnapshot {
    handle: TableHandle,
    schema: SchemaRef,
    batches: Vec<FederatedBatch>,
}

/// Query-layer bindings supplied by trusted provider adapters. Each mapping has
/// one immutable resource and one schema per branch and source epoch.
#[derive(Default)]
pub struct FederationRegistry {
    sources: HashMap<SourceKey, Arc<ArrowSnapshot>>,
}

impl FederationRegistry {
    /// Register the exact source snapshot represented by these batches. The
    /// native handle is checked again when the injected plugin resolves it.
    pub fn register(
        &mut self,
        manifest: &SemanticSnapshot,
        handle: TableHandle,
        batches: Vec<FederatedBatch>,
    ) -> Result<()> {
        let schema = arrow_schema(&handle)?;
        for rows in &batches {
            if rows.batch.schema() != schema || rows.batch.num_rows() != rows.evidence.len() {
                return Err(invalid("batch schema or row evidence does not match"));
            }
            for row in &rows.evidence {
                if row.fact.tenant != manifest.branch.tenant {
                    return Err(Error::PermissionDenied);
                }
                // External tuples are Stated input. Inferred results require
                // caller-specific authorized proof projection by the scheduler.
                if row.fact.kind != FactKind::Stated {
                    return Err(invalid("federated source rows must have Stated evidence"));
                }
            }
        }
        match self
            .sources
            .entry(SourceKey::new(manifest, &handle.mapping))
        {
            Entry::Vacant(slot) => {
                slot.insert(Arc::new(ArrowSnapshot {
                    handle,
                    schema,
                    batches,
                }));
                Ok(())
            }
            Entry::Occupied(_) => Err(invalid("this snapshot mapping is already registered")),
        }
    }

    /// Bind independently of the DataFusion catalog's global table-name space.
    /// Keep the returned provider inside the requesting session.
    pub async fn resolve(
        &self,
        federation: &dyn FederationProvider,
        security: Arc<dyn SecurityEvaluator>,
        manifest: &SemanticSnapshot,
        auth: &AuthContext,
        mapping: &VirtualMappingId,
    ) -> Result<Arc<GovernedTable>> {
        if auth.snapshot.branch != manifest.branch || auth.snapshot.commit != manifest.commit {
            return Err(Error::PermissionDenied);
        }
        let source = self
            .sources
            .get(&SourceKey::new(manifest, mapping))
            .ok_or(Error::PermissionDenied)?;
        let handle = federation.resolve_table_provider(mapping).await?;
        if handle != source.handle {
            return Err(Error::PermissionDenied);
        }
        let schema = if auth.snapshot.valid_at.is_none() {
            // Check capability even when there are no rows to scan.
            security.historical_grants(auth, &[]).await?.into_rows(0)?;
            if [HISTORY_START, HISTORY_END]
                .iter()
                .any(|name| source.schema.column_with_name(name).is_some())
            {
                return Err(invalid("source columns collide with the history interval"));
            }
            let mut fields = source.schema.fields().to_vec();
            fields.push(Arc::new(Field::new(HISTORY_START, DataType::Int64, false)));
            fields.push(Arc::new(Field::new(HISTORY_END, DataType::Int64, true)));
            Arc::new(Schema::new(fields))
        } else {
            source.schema.clone()
        };
        Ok(Arc::new(GovernedTable(Arc::new(GovernedPartition {
            source: source.clone(),
            schema,
            auth: auth.clone(),
            security,
        }))))
    }
}

/// A request-bound DataFusion provider. Physical projection and LIMIT follow
/// authorization, including for a zero-column count scan.
#[derive(Debug)]
pub struct GovernedTable(Arc<GovernedPartition>);

impl GovernedTable {
    pub fn scan_plan(
        &self,
        projection: Option<&Vec<usize>>,
        limit: Option<usize>,
    ) -> DfResult<Arc<dyn ExecutionPlan>> {
        Ok(Arc::new(StreamingTableExec::try_new(
            self.schema(),
            vec![self.0.clone()],
            projection,
            [],
            false,
            limit,
        )?))
    }
}

#[async_trait]
impl TableProvider for GovernedTable {
    fn schema(&self) -> SchemaRef {
        self.0.schema.clone()
    }
    fn table_type(&self) -> TableType {
        TableType::View
    }
    async fn scan(
        &self,
        _: &dyn Session,
        projection: Option<&Vec<usize>>,
        filters: &[Expr],
        limit: Option<usize>,
    ) -> DfResult<Arc<dyn ExecutionPlan>> {
        if !filters.is_empty() {
            return Err(DataFusionError::Plan(
                "federated filters must be evaluated above the scan".into(),
            ));
        }
        self.scan_plan(projection, limit)
    }
}

#[derive(Clone)]
struct GovernedPartition {
    source: Arc<ArrowSnapshot>,
    schema: SchemaRef,
    auth: AuthContext,
    security: Arc<dyn SecurityEvaluator>,
}

impl fmt::Debug for GovernedPartition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GovernedPartition")
    }
}

impl GovernedPartition {
    async fn historical(
        &self,
        rows: &FederatedBatch,
        offset: usize,
        n: usize,
    ) -> DfResult<Option<RecordBatch>> {
        let evidence = &rows.evidence[offset..offset + n];
        let handles = evidence.iter().map(|r| r.fact.clone()).collect::<Vec<_>>();
        let grants = self
            .security
            .historical_grants(&self.auth, &handles)
            .await
            .and_then(|cert| cert.into_rows(n))
            .map_err(|_| {
                DataFusionError::Execution("federation history authorization failed".into())
            })?;
        let mut indices = Vec::new();
        let mut starts = Vec::new();
        let mut ends = Vec::new();
        for (i, (row, grants)) in evidence.iter().zip(grants).enumerate() {
            for valid in grants.into_iter().filter_map(|g| row.valid.intersection(g)) {
                indices.push(i as u32);
                starts.push(valid.start().0);
                ends.push(valid.end().map(|t| t.0));
            }
        }
        if indices.is_empty() {
            return Ok(None);
        }
        let mut columns = if rows.batch.num_columns() == 0 {
            vec![]
        } else {
            take_record_batch(&rows.batch.slice(offset, n), &UInt32Array::from(indices))?
                .columns()
                .to_vec()
        };
        columns.push(Arc::new(Int64Array::from(starts)));
        columns.push(Arc::new(Int64Array::from(ends)));
        Ok(Some(RecordBatch::try_new(self.schema.clone(), columns)?))
    }
    /// Limit evidence and bitmap indexes per evaluator call. Use Arrow take
    /// on supported primitive/string arrays so returned buffers contain only
    /// the selected rows.
    async fn visible(
        &self,
        rows: &FederatedBatch,
        offset: usize,
        n: usize,
    ) -> DfResult<Option<RecordBatch>> {
        let Some(at) = self.auth.snapshot.valid_at else {
            return self.historical(rows, offset, n).await;
        };
        let mut candidates = Vec::with_capacity(n);
        let mut positions = Vec::with_capacity(n);
        for (i, row) in rows.evidence[offset..offset + n].iter().enumerate() {
            if row.valid.contains(at) {
                candidates.push(row.fact.clone());
                positions.push(i as u32);
            }
        }
        if candidates.is_empty() {
            return Ok(None);
        }
        let allowed = self
            .security
            .filter_facts(&self.auth, &candidates)
            .await
            .map_err(|_| DataFusionError::Execution("federation authorization failed".into()))?;
        if allowed
            .max()
            .is_some_and(|i| i as usize >= candidates.len())
        {
            return Err(DataFusionError::Execution(
                "invalid federation authorization response".into(),
            ));
        }
        if allowed.is_empty() {
            return Ok(None);
        }
        if rows.batch.num_columns() == 0 {
            return Ok(Some(rows.batch.slice(offset, allowed.len() as usize)));
        }
        let indices = UInt32Array::from_iter_values(allowed.iter().map(|i| positions[i as usize]));
        Ok(Some(take_record_batch(
            &rows.batch.slice(offset, n),
            &indices,
        )?))
    }
}

impl PartitionStream for GovernedPartition {
    fn schema(&self) -> &SchemaRef {
        &self.schema
    }

    fn execute(&self, _: Arc<TaskContext>) -> SendableRecordBatchStream {
        let partition = self.clone();
        let batches = stream::try_unfold(
            (partition, 0, 0),
            |(partition, mut index, mut offset)| async move {
                while let Some(rows) = partition.source.batches.get(index) {
                    if offset == rows.batch.num_rows() {
                        index += 1;
                        offset = 0;
                        continue;
                    }
                    let n = (rows.batch.num_rows() - offset).min(4096);
                    let visible = partition.visible(rows, offset, n).await?;
                    offset += n;
                    if let Some(batch) = visible {
                        return Ok(Some((batch, (partition, index, offset))));
                    }
                }
                Ok(None)
            },
        );
        Box::pin(RecordBatchStreamAdapter::new(self.schema.clone(), batches))
    }
}
