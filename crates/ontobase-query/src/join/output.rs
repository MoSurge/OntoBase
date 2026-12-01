use std::{collections::BTreeSet, sync::Arc};

use arrow::{
    array::{ArrayRef, BinaryBuilder, Int64Builder, UInt8Builder, UInt64Builder},
    datatypes::{DataType, Field, Schema, SchemaRef},
    record_batch::RecordBatch,
};
use datafusion_common::{DataFusionError, Result};
use ontobase_traits::{EncodedValue, FactRecord, TrustTier};

use super::{
    Atom, JoinContext, Term,
    budget::{JoinReservation, df_error},
    node,
};

pub(super) struct Shape {
    /// Terms use compact variable slots. Atom order is the optimizer's probe preference.
    pub atoms: Vec<Atom>,
    pub variables: usize,
    evidence_order: Vec<usize>,
    pub schema: SchemaRef,
}
impl Shape {
    pub fn new(mut atoms: Vec<Atom>) -> Result<Self> {
        let ids = atoms.iter().map(|atom| atom.id).collect::<BTreeSet<_>>();
        if atoms.is_empty() || atoms.len() != ids.len() {
            return Err(DataFusionError::Plan(
                "FreeJoinExec needs a nonempty list of unique atom ids".into(),
            ));
        }
        let mut vars = BTreeSet::new();
        for atom in &atoms {
            if let Term::Const(value) = atom.subject
                && node(value).is_none()
            {
                return Err(DataFusionError::Plan(
                    "subject constants must be node ids".into(),
                ));
            }
            for term in [atom.subject, atom.object] {
                if let Term::Var(id) = term {
                    vars.insert(id);
                }
            }
        }
        let mut fields = Vec::new();
        let mut slots = [0u8; 256];
        for (slot, id) in vars.iter().enumerate() {
            slots[usize::from(*id)] = slot as u8;
            fields.push(Field::new(format!("v{id}"), DataType::Binary, false));
        }
        for atom in &mut atoms {
            for term in [&mut atom.subject, &mut atom.object] {
                if let Term::Var(id) = term {
                    *id = slots[usize::from(*id)];
                }
            }
        }
        let mut evidence_order = (0..atoms.len()).collect::<Vec<_>>();
        evidence_order.sort_unstable_by_key(|&i| atoms[i].id);
        for &index in &evidence_order {
            let id = atoms[index].id;
            fields.push(Field::new(format!("fact_id_{id}"), DataType::UInt64, false));
            fields.push(Field::new(
                format!("fact_kind_{id}"),
                DataType::UInt8,
                false,
            ));
        }
        fields.extend([
            Field::new("valid_start_ns", DataType::Int64, false),
            Field::new("valid_end_ns", DataType::Int64, true),
            Field::new("trust_tier", DataType::UInt8, false),
        ]);
        Ok(Self {
            atoms,
            variables: vars.len(),
            evidence_order,
            schema: Arc::new(Schema::new(fields)),
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Witness {
    id: u64,
    kind: u8,
    start: i64,
    end: Option<i64>,
    trust: TrustTier,
}
impl From<&FactRecord> for Witness {
    fn from(row: &FactRecord) -> Self {
        Self {
            id: u64::from_be_bytes(row.handle.id.to_be_bytes()),
            kind: row.handle.kind as u8,
            start: row.valid.start().0,
            end: row.valid.end().map(|t| t.0),
            trust: row.handle.trust,
        }
    }
}

pub(super) struct Group {
    pub rows: Vec<Witness>,
    bytes: JoinReservation,
}
impl Group {
    pub fn new(ctx: &JoinContext) -> Result<Self> {
        Ok(Self {
            rows: Vec::new(),
            bytes: ctx.reserve(size_of::<Self>() + 32).map_err(df_error)?,
        })
    }
    pub fn push(&mut self, row: &FactRecord) -> Result<()> {
        if self.rows.len() == self.rows.capacity() {
            let additional = self.rows.capacity().max(1);
            self.bytes
                .grow(additional * size_of::<Witness>())
                .map_err(df_error)?;
            self.rows.reserve_exact(additional);
        }
        self.rows.push(Witness::from(row));
        Ok(())
    }
}

pub(super) struct Batch {
    shape: Arc<Shape>,
    vars: Vec<BinaryBuilder>,
    evidence: Vec<(UInt64Builder, UInt8Builder)>,
    start: Int64Builder,
    end: Int64Builder,
    trust: UInt8Builder,
    _memory: JoinReservation,
    pub len: usize,
}
impl Batch {
    pub fn new(shape: Arc<Shape>, ctx: &JoinContext, capacity: usize) -> Result<Self> {
        // Arrow validity, offsets, values and per-column aligned allocation slack.
        let columns = shape.schema.fields().len();
        let row_bytes = 24 * shape.variables + 16 * shape.atoms.len() + 32;
        let bytes = capacity
            .saturating_mul(row_bytes)
            .saturating_add(columns * 512);
        let memory = ctx.reserve(bytes).map_err(df_error)?;
        Ok(Self {
            vars: (0..shape.variables)
                .map(|_| BinaryBuilder::with_capacity(capacity, capacity * 17))
                .collect(),
            evidence: (0..shape.atoms.len())
                .map(|_| {
                    (
                        UInt64Builder::with_capacity(capacity),
                        UInt8Builder::with_capacity(capacity),
                    )
                })
                .collect(),
            start: Int64Builder::with_capacity(capacity),
            end: Int64Builder::with_capacity(capacity),
            trust: UInt8Builder::with_capacity(capacity),
            shape,
            len: 0,
            _memory: memory,
        })
    }
    /// All atom domains are nonempty before expanding any bag multiplicities.
    pub fn emit(
        &mut self,
        vars: &[Option<EncodedValue>],
        groups: &[Arc<Group>],
        positions: &[usize],
    ) -> Result<bool> {
        let mut start = i64::MIN;
        let mut end: Option<i64> = None;
        let mut trust = TrustTier::SystemVerified;
        for (group, &i) in groups.iter().zip(positions) {
            let w = group.rows[i];
            start = start.max(w.start);
            if let Some(finish) = w.end {
                end = Some(end.map_or(finish, |end| end.min(finish)));
            }
            trust = trust.combine(w.trust);
        }
        if end.is_some_and(|end| start >= end) {
            return Ok(false);
        }
        for (var, builder) in vars.iter().zip(&mut self.vars) {
            let value =
                var.ok_or_else(|| DataFusionError::Internal("unbound FreeJoin output".into()))?;
            builder.append_value(value.as_bytes());
        }
        for (&i, (id, kind)) in self.shape.evidence_order.iter().zip(&mut self.evidence) {
            let w = groups[i].rows[positions[i]];
            id.append_value(w.id);
            kind.append_value(w.kind);
        }
        self.start.append_value(start);
        self.end.append_option(end);
        self.trust.append_value(trust as u8);
        self.len += 1;
        Ok(true)
    }
    pub fn finish(mut self) -> Result<RecordBatch> {
        let mut arrays: Vec<ArrayRef> = self
            .vars
            .iter_mut()
            .map(|x| Arc::new(x.finish()) as ArrayRef)
            .collect();
        for (ids, kinds) in &mut self.evidence {
            arrays.push(Arc::new(ids.finish()));
            arrays.push(Arc::new(kinds.finish()));
        }
        arrays.push(Arc::new(self.start.finish()));
        arrays.push(Arc::new(self.end.finish()));
        arrays.push(Arc::new(self.trust.finish()));
        Ok(RecordBatch::try_new(self.shape.schema.clone(), arrays)?)
    }
}
