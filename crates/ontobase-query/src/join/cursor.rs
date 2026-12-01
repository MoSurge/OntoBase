use std::sync::Arc;

use arrow::record_batch::RecordBatch;
use datafusion_common::{DataFusionError, Result};
use futures_util::StreamExt;
use ontobase_traits::{EncodedValue, FactRecord};

use super::{
    Atom, JoinContext, Probe, ProbeDirection, Relation, RowStream, Term,
    budget::{JoinReservation, budget_error, df_error},
    node,
    output::{Batch, Group, Shape},
};

#[derive(Clone)]
struct Prefix {
    vars: Vec<Option<EncodedValue>>,
    groups: Vec<Option<Arc<Group>>>,
}
impl Prefix {
    fn value(&self, term: Term) -> Option<EncodedValue> {
        match term {
            Term::Var(i) => self.vars[usize::from(i)],
            Term::Const(v) => Some(v),
        }
    }
    fn bind(&mut self, term: Term, value: EncodedValue) -> bool {
        if let Some(bound) = self.value(term) {
            return bound == value;
        }
        if let Term::Var(i) = term {
            self.vars[usize::from(i)] = Some(value);
        }
        true
    }
    // A scalar bound earlier as an object cannot match the subject of a later atom.
    fn probe(&self, atom: Atom) -> Option<Probe> {
        let subject = match self.value(atom.subject) {
            Some(v) => Some(node(v)?),
            None => None,
        };
        let object = self.value(atom.object);
        let direction = if subject.is_none() && object.is_some() {
            ProbeDirection::Incoming
        } else {
            ProbeDirection::Outgoing
        };
        Some(Probe {
            subject,
            predicate: atom.predicate,
            object,
            direction,
        })
    }
}

fn bindings(probe: Probe) -> u8 {
    u8::from(probe.subject.is_some()) + u8::from(probe.object.is_some())
}

const SHORT_ROW: usize = 64;

/// A constant endpoint's directional fanout stays fixed for the lifetime of
/// this physical plan and its pinned relation. Use it once for point probes,
/// including when a parameter was bound to a hub before execution.
pub(super) fn point_hints(
    atoms: &[Atom],
    relation: &dyn Relation,
    degree_aware: bool,
) -> Arc<[Option<ProbeDirection>]> {
    atoms
        .iter()
        .map(|atom| {
            if !degree_aware {
                return None;
            }
            let (subject, object, direction) = match (atom.subject, atom.object) {
                (Term::Const(s), Term::Var(_)) => (node(s), None, ProbeDirection::Outgoing),
                (Term::Var(_), Term::Const(o)) => (None, Some(o), ProbeDirection::Incoming),
                _ => return None,
            };
            let fanout = relation.estimate(Probe {
                subject,
                predicate: atom.predicate,
                object,
                direction,
            })?;
            match (direction, fanout) {
                // Keep naturally short outgoing probes. For an anchored hub, look
                // up the fully bound edge from the candidate's opposite endpoint.
                (ProbeDirection::Outgoing, 0..=SHORT_ROW) => Some(ProbeDirection::Outgoing),
                (ProbeDirection::Outgoing, _) => Some(ProbeDirection::Incoming),
                (ProbeDirection::Incoming, 0..=SHORT_ROW) => None,
                (ProbeDirection::Incoming, _) => Some(ProbeDirection::Outgoing),
            }
        })
        .collect()
}

struct Work {
    limits: JoinContext,
    relation: Arc<dyn Relation>,
    point_hints: Arc<[Option<ProbeDirection>]>,
    returned: usize,
    combinations: usize,
}
impl Work {
    fn point(&self, index: usize, probe: Probe) -> Probe {
        if !self.limits.options().degree_aware || bindings(probe) != 2 {
            return probe;
        }
        if let Some(direction) = self.point_hints[index] {
            return Probe { direction, ..probe };
        }
        let outgoing = self.relation.estimate(probe).unwrap_or(usize::MAX);
        // Keep ordinary short rows on their native index with one synopsis lookup.
        if outgoing <= SHORT_ROW {
            return probe;
        }
        let incoming = Probe {
            direction: ProbeDirection::Incoming,
            ..probe
        };
        if self
            .relation
            .estimate(incoming)
            .is_some_and(|cost| cost < outgoing)
        {
            incoming
        } else {
            probe
        }
    }
    fn driver(&self, atoms: &[Atom], prefix: &Prefix) -> Option<(usize, Probe)> {
        let mut best = None;
        let mut best_rank = 0;
        let mut best_cost = None;
        for (i, &atom) in atoms.iter().enumerate() {
            if prefix.groups[i].is_some() {
                continue;
            }
            let probe = prefix.probe(atom)?;
            let rank = bindings(probe);
            if rank == 2 {
                return Some((i, self.point(i, probe)));
            }
            if best.is_none() || rank > best_rank {
                best = Some((i, probe));
                best_rank = rank;
                best_cost = None;
            } else if rank == best_rank && self.limits.options().degree_aware {
                let (_, current) = best?;
                let cost = *best_cost
                    .get_or_insert_with(|| self.relation.estimate(current).unwrap_or(usize::MAX));
                if cost > SHORT_ROW
                    && let Some(cheaper) = self.relation.estimate(probe)
                    && cheaper < cost
                {
                    best = Some((i, probe));
                    best_cost = Some(cheaper);
                }
            }
        }
        best
    }
    async fn open(&self, probe: Probe) -> Result<RowStream> {
        self.limits.probe().map_err(df_error)?;
        self.relation
            .scan(probe, &self.limits)
            .await
            .map_err(df_error)
    }
    async fn read(&mut self, stream: &mut RowStream, probe: Probe) -> Result<Option<FactRecord>> {
        let Some(row) = stream.next().await.transpose().map_err(df_error)? else {
            return Ok(None);
        };
        // Bound even a third-party source that forgets to meter its own scan.
        self.returned += 1;
        let max = self.limits.options().max_visits;
        if self.returned > max {
            return Err(budget_error("source rows", max));
        }
        if self.returned.is_multiple_of(256) {
            tokio::task::yield_now().await;
            self.limits.check().map_err(df_error)?;
        }
        if row.predicate != probe.predicate
            || probe.subject.is_some_and(|s| s != row.subject)
            || probe.object.is_some_and(|o| o != row.object)
        {
            return Err(DataFusionError::Execution(
                "graph source returned a row outside its index probe".into(),
            ));
        }
        Ok(Some(row))
    }
    async fn combination(&mut self) -> Result<()> {
        self.combinations += 1;
        let max = self.limits.options().max_visits;
        if self.combinations > max {
            return Err(budget_error("witness combinations", max));
        }
        if self.combinations.is_multiple_of(256) {
            tokio::task::yield_now().await;
            self.limits.check().map_err(df_error)?;
        }
        Ok(())
    }
}

/// One prefix intersection. Driver rows with equal (s,o) share all point probes.
/// The remaining exact predicates must all match before any products are formed.
struct Frame {
    prefix: Prefix,
    driver: usize,
    probe: Probe,
    scan: RowStream,
    pending: Option<FactRecord>,
    ended: bool,
}
impl Frame {
    async fn open(prefix: Prefix, shape: &Shape, work: &Work) -> Result<Option<Self>> {
        let Some((driver, probe)) = work.driver(&shape.atoms, &prefix) else {
            return Ok(None);
        };
        let scan = work.open(probe).await?;
        Ok(Some(Self {
            prefix,
            driver,
            probe,
            scan,
            pending: None,
            ended: false,
        }))
    }
    async fn next_prefix(&mut self, shape: &Shape, work: &mut Work) -> Result<Option<Prefix>> {
        while !self.ended {
            let first = match self.pending.take() {
                Some(row) => row,
                None => match work.read(&mut self.scan, self.probe).await? {
                    Some(row) => row,
                    None => {
                        self.ended = true;
                        break;
                    }
                },
            };
            let pair = (first.subject, first.object);
            let mut next = self.prefix.clone();
            let atom = shape.atoms[self.driver];
            if !next.bind(atom.subject, EncodedValue::node(first.subject))
                || !next.bind(atom.object, first.object)
            {
                continue;
            }
            let mut group = Group::new(&work.limits)?;
            group.push(&first)?;
            loop {
                match work.read(&mut self.scan, self.probe).await? {
                    Some(row) if (row.subject, row.object) == pair => group.push(&row)?,
                    Some(row) => {
                        self.pending = Some(row);
                        break;
                    }
                    None => {
                        self.ended = true;
                        break;
                    }
                }
            }
            next.groups[self.driver] = Some(Arc::new(group));
            if Self::intersect(shape, work, &mut next).await? {
                return Ok(Some(next));
            }
        }
        Ok(None)
    }
    async fn intersect(shape: &Shape, work: &mut Work, next: &mut Prefix) -> Result<bool> {
        for (i, &atom) in shape.atoms.iter().enumerate() {
            if next.groups[i].is_some() {
                continue;
            }
            let Some(probe) = next.probe(atom) else {
                return Ok(false);
            };
            if bindings(probe) != 2 {
                continue;
            }
            let probe = work.point(i, probe);
            let mut exact = work.open(probe).await?;
            let Some(first) = work.read(&mut exact, probe).await? else {
                return Ok(false);
            };
            let mut group = Group::new(&work.limits)?;
            group.push(&first)?;
            while let Some(row) = work.read(&mut exact, probe).await? {
                group.push(&row)?;
            }
            next.groups[i] = Some(Arc::new(group));
        }
        Ok(true)
    }
}

/// Advances Cartesian bag multiplicity one witness tuple at a time, after all
/// variable bindings pass the N-way intersection.
struct Product {
    vars: Vec<Option<EncodedValue>>,
    groups: Vec<Arc<Group>>,
    position: Vec<usize>,
}
impl Product {
    fn advance(&mut self) -> bool {
        for (group, offset) in self.groups.iter().zip(&mut self.position).rev() {
            *offset += 1;
            if *offset != group.rows.len() {
                return true;
            }
            *offset = 0;
        }
        false
    }
}

pub(super) struct Cursor {
    shape: Arc<Shape>,
    work: Work,
    pub limits: JoinContext,
    frames: Vec<Frame>,
    initial: Option<Prefix>,
    product: Option<Product>,
    rows: usize,
    _stack_memory: JoinReservation,
}
impl Cursor {
    pub fn new(
        shape: Arc<Shape>,
        relation: Arc<dyn Relation>,
        point_hints: Arc<[Option<ProbeDirection>]>,
        limits: JoinContext,
    ) -> Result<Self> {
        let atoms = shape.atoms.len();
        // At most one frame per atom plus the transient child and terminal product.
        let frame_bytes =
            size_of::<Frame>() + shape.variables * size_of::<Option<EncodedValue>>() + atoms * 24;
        let stack_memory = limits
            .reserve((atoms + 2) * frame_bytes)
            .map_err(df_error)?;
        let prefix = Prefix {
            vars: vec![None; shape.variables],
            groups: vec![None; atoms],
        };
        Ok(Self {
            shape,
            work: Work {
                relation,
                point_hints,
                limits: limits.clone(),
                returned: 0,
                combinations: 0,
            },
            limits,
            frames: Vec::with_capacity(atoms),
            initial: Some(prefix),
            product: None,
            rows: 0,
            _stack_memory: stack_memory,
        })
    }
    pub async fn next_batch(&mut self) -> Result<Option<RecordBatch>> {
        self.limits.check().map_err(df_error)?;
        if let Some(initial) = self.initial.take()
            && let Some(frame) = Frame::open(initial, &self.shape, &self.work).await?
        {
            self.frames.push(frame);
        }
        if self.frames.is_empty() {
            return Ok(None);
        }
        let options = self.limits.options();
        let capacity = options.batch_rows.min(options.max_rows.saturating_add(1));
        let mut batch = Batch::new(self.shape.clone(), &self.limits, capacity)?;
        while batch.len < capacity {
            if let Some(product) = &mut self.product {
                self.work.combination().await?;
                if batch.emit(&product.vars, &product.groups, &product.position)? {
                    self.rows += 1;
                    if self.rows > options.max_rows {
                        return Err(budget_error("output rows", options.max_rows));
                    }
                }
                if !product.advance() {
                    self.product = None;
                }
                continue;
            }
            let Some(top) = self.frames.last_mut() else {
                break;
            };
            let Some(prefix) = top.next_prefix(&self.shape, &mut self.work).await? else {
                self.frames.pop();
                continue;
            };
            if prefix.groups.iter().all(Option::is_some) {
                let position = vec![0; prefix.groups.len()];
                self.product = Some(Product {
                    vars: prefix.vars,
                    groups: prefix.groups.into_iter().flatten().collect(),
                    position,
                });
            } else if let Some(next) = Frame::open(prefix, &self.shape, &self.work).await? {
                self.frames.push(next);
            }
        }
        self.limits.check().map_err(df_error)?;
        if batch.len == 0 {
            Ok(None)
        } else {
            batch.finish().map(Some)
        }
    }
}
