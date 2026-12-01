//! Snapshot-scoped multiway graph join executed as a DataFusion leaf operator.
mod budget;
mod cursor;
mod output;
#[cfg(test)]
mod tests;

use std::{fmt, pin::Pin, sync::Arc};

use arrow::datatypes::SchemaRef;
use datafusion_common::{DataFusionError, Result};
use datafusion_execution::TaskContext;
use datafusion_physical_expr::EquivalenceProperties;
use datafusion_physical_plan::{
    DisplayAs, DisplayFormatType, ExecutionPlan, Partitioning, PlanProperties,
    SendableRecordBatchStream,
    execution_plan::{Boundedness, EmissionType},
    stream::RecordBatchStreamAdapter,
};
use futures_util::stream;
use ontobase_traits::{EncodedValue, FactRecord, NodeId, PredId, async_trait};

pub use budget::{JoinBudgetExceeded, JoinOptions};
pub(crate) use budget::{JoinContext, JoinReservation};

pub(crate) type RowStream =
    Pin<Box<dyn futures_core::Stream<Item = ontobase_traits::Result<FactRecord>> + Send>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Term {
    Var(u8),
    Const(EncodedValue),
}

/// The atom's declared id fixes its evidence columns across optimizer permutations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Atom {
    pub id: u8,
    pub subject: Term,
    pub predicate: PredId,
    pub object: Term,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeDirection {
    Outgoing,
    Incoming,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Probe {
    pub subject: Option<NodeId>,
    pub predicate: PredId,
    pub object: Option<EncodedValue>,
    pub direction: ProbeDirection,
}

/// An immutable, authorization-filtered relation at one pinned query snapshot.
/// Estimates describe physical fanout and may be unknown. Every scan obeys both
/// bound endpoints; its direction selects an index, without changing semantics.
#[async_trait]
pub(crate) trait Relation: Send + Sync {
    fn estimate(&self, probe: Probe) -> Option<usize>;
    /// Charge physical visits (including skipped entries) and retained buffers
    /// to `limits`. Grouping equal endpoint pairs improves prefix reuse.
    async fn scan(&self, probe: Probe, limits: &JoinContext) -> ontobase_traits::Result<RowStream>;
}

fn node(value: EncodedValue) -> Option<NodeId> {
    NodeId::from_be_bytes(value.as_bytes().try_into().ok()?).ok()
}

pub struct FreeJoinExec {
    shape: Arc<output::Shape>,
    point_hints: Arc<[Option<ProbeDirection>]>,
    relation: Arc<dyn Relation>,
    options: JoinOptions,
    properties: Arc<PlanProperties>,
}

impl FreeJoinExec {
    pub(crate) fn try_new(
        atoms: Vec<Atom>,
        relation: Arc<dyn Relation>,
        options: JoinOptions,
    ) -> Result<Self> {
        if options.batch_rows == 0 || options.batch_rows > (i32::MAX as usize / 17) {
            return Err(DataFusionError::Plan(
                "batch_rows exceeds Arrow binary offset limits or is zero".into(),
            ));
        }
        let shape = Arc::new(output::Shape::new(atoms)?);
        let point_hints =
            cursor::point_hints(&shape.atoms, relation.as_ref(), options.degree_aware);
        let properties = Arc::new(PlanProperties::new(
            EquivalenceProperties::new(shape.schema.clone()),
            Partitioning::UnknownPartitioning(1),
            EmissionType::Incremental,
            Boundedness::Bounded,
        ));
        Ok(Self {
            shape,
            point_hints,
            relation,
            options,
            properties,
        })
    }
}

impl fmt::Debug for FreeJoinExec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FreeJoinExec")
            .field("atoms", &self.shape.atoms.len())
            .finish()
    }
}

impl DisplayAs for FreeJoinExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "FreeJoinExec: atoms={}, degree_aware={}",
            self.shape.atoms.len(),
            self.options.degree_aware
        )
    }
}

impl ExecutionPlan for FreeJoinExec {
    fn name(&self) -> &'static str {
        "FreeJoinExec"
    }
    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }
    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        vec![]
    }
    fn with_new_children(
        self: Arc<Self>,
        children: Vec<Arc<dyn ExecutionPlan>>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        if !children.is_empty() {
            return Err(DataFusionError::Plan(
                "FreeJoinExec is a relation-source leaf".into(),
            ));
        }
        Ok(self)
    }
    /// Poll the resulting stream on a Tokio runtime with time enabled.
    fn execute(
        &self,
        partition: usize,
        task: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        if partition != 0 {
            return Err(DataFusionError::Execution(
                "FreeJoinExec has one partition".into(),
            ));
        }
        let limits = JoinContext::new(self.options.clone(), task.memory_pool())?;
        let cursor = cursor::Cursor::new(
            self.shape.clone(),
            self.relation.clone(),
            self.point_hints.clone(),
            limits,
        )?;
        let schema: SchemaRef = self.shape.schema.clone();
        let batches = stream::try_unfold(cursor, |mut cursor| async move {
            let deadline = cursor.limits.deadline();
            tokio::runtime::Handle::try_current().map_err(|_| {
                DataFusionError::Execution("FreeJoinExec requires a Tokio timer".into())
            })?;
            let batch = tokio::time::timeout_at(deadline.into(), cursor.next_batch())
                .await
                .map_err(|_| budget::df_error(cursor.limits.timeout_error()))??;
            Ok::<_, DataFusionError>(batch.map(|batch| (batch, cursor)))
        });
        Ok(Box::pin(RecordBatchStreamAdapter::new(schema, batches)))
    }
}
