use super::{
    Dialect, LanguageError, QueryResult, QueryRow, Result, Witness,
    bind::*,
    scalar::{Cell, Decimal},
};
use arrow::array::{
    Array, ArrayRef, BinaryArray, Int64Array, RecordBatch, UInt8Array, UInt64Array,
};
use futures_util::TryStreamExt;
use ontobase_id::{DecimalScale, EncodedValue, NodeId, Value};
use ontobase_metamodel::Datatype;
use ontobase_query::{
    QueryRelation, QuerySession,
    join::JoinOptions,
    planner::{Pattern, Slot, Template},
};
use ontobase_runtime::OntoBase;
use ontobase_traits::{PredId, TimestampNs, ValidInterval};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};
mod reach;

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
struct Evidence(u64, u8);
struct Raw {
    vars: BTreeMap<u8, EncodedValue>,
    evidence: Vec<Evidence>,
    start: i64,
    end: Option<i64>,
    trust: u8,
}
impl Raw {
    fn element(&self, r: ElementRef, p: &Plan, d: Dialect) -> Result<u64> {
        match r {
            ElementRef::Node(n) => p.constants.get(&n).copied().or_else(|| {
                let value = self.vars.get(&n)?;
                let be = value.as_bytes().try_into().ok()?;
                NodeId::from_be_bytes(be)
                    .ok()
                    .map(|_| u64::from_be_bytes(be))
            }),
            ElementRef::Edge(i) => self.evidence.get(i).map(|w| w.0),
        }
        .ok_or_else(|| LanguageError::internal(d))
    }
}
struct PropertyRow {
    start: i64,
    end: Option<i64>,
    value: Cell,
    evidence: Evidence,
    trust: u8,
}
type Lookup = BTreeMap<(u64, PredId), Vec<PropertyRow>>;
#[derive(Ord, PartialOrd, Eq, PartialEq)]
struct Row {
    values: Vec<Cell>,
    start: i64,
    end: Option<i64>,
    evidence: Vec<Evidence>,
    trust: u8,
}

/// The parent request partitions the physical work allowance among all planned
/// probes. Memory for Arrow execution and retained frontend rows is disjoint.
struct Budget {
    d: Dialect,
    options: JoinOptions,
    start: Instant,
    remaining: usize,
    work: usize,
}
impl Budget {
    fn new(d: Dialect, options: JoinOptions, start: Instant) -> Self {
        Self {
            d,
            start,
            remaining: options.max_bytes / 2,
            work: options.max_visits / 2,
            options,
        }
    }
    fn hold(&mut self, n: usize) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(n)
            .ok_or_else(|| LanguageError::budget(self.d, "frontend bytes"))?;
        Ok(())
    }
    fn visit(&mut self, n: usize) -> Result<()> {
        self.work = self
            .work
            .checked_sub(n)
            .ok_or_else(|| LanguageError::budget(self.d, "frontend visits"))?;
        if self.start.elapsed() >= self.options.timeout {
            return Err(LanguageError::timeout(self.d));
        }
        Ok(())
    }
    fn share(&self, n: usize) -> JoinOptions {
        let mut o = self.options.clone();
        o.max_visits = o.max_visits / 2 / n;
        o.max_probes /= n;
        o.max_bytes /= 4;
        o.timeout = o.timeout.saturating_sub(self.start.elapsed());
        o.batch_rows = o.batch_rows.min(64);
        o
    }
}
fn col<'a, T: Array + 'static>(d: Dialect, b: &'a RecordBatch, name: &str) -> Result<&'a T> {
    b.column_by_name(name)
        .and_then(|a: &ArrayRef| a.as_any().downcast_ref())
        .ok_or_else(|| LanguageError::internal(d))
}
async fn scan(
    session: &QuerySession,
    patterns: &[Pattern],
    params: &[EncodedValue],
    share: usize,
    budget: &mut Budget,
) -> Result<Vec<Raw>> {
    budget.visit(1)?;
    let d = budget.d;
    let template = Template::new(patterns.to_vec()).map_err(|e| LanguageError::backend(d, &e))?;
    let plan = session
        .prepare(&template, &[])
        .map_err(|e| LanguageError::backend(d, &e))?;
    let mut stream = session
        .execute(&plan, params, QueryRelation::Ontology, budget.share(share))
        .map_err(|e| LanguageError::backend(d, &e))?;
    let slots = patterns
        .iter()
        .flat_map(|p| [p.subject, p.object])
        .filter_map(|s| if let Slot::Var(v) = s { Some(v) } else { None })
        .collect::<BTreeSet<_>>();
    let mut rows = Vec::new();
    while let Some(batch) = stream
        .try_next()
        .await
        .map_err(|e| LanguageError::backend(d, &e))?
    {
        let starts = col::<Int64Array>(d, &batch, "valid_start_ns")?;
        let ends = col::<Int64Array>(d, &batch, "valid_end_ns")?;
        let trust = col::<UInt8Array>(d, &batch, "trust_tier")?;
        let variables = slots
            .iter()
            .map(|&i| Ok((i, col::<BinaryArray>(d, &batch, &format!("v{i}"))?)))
            .collect::<Result<Vec<_>>>()?;
        let evidence = (0..patterns.len())
            .map(|i| {
                Ok((
                    col::<UInt64Array>(d, &batch, &format!("fact_id_{i}"))?,
                    col::<UInt8Array>(d, &batch, &format!("fact_kind_{i}"))?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        for i in 0..batch.num_rows() {
            budget.visit(1)?;
            budget.hold(256 + variables.len() * 96 + evidence.len() * 32)?;
            let vars = variables
                .iter()
                .map(|(slot, col)| {
                    let value = EncodedValue::from_bytes(col.value(i))
                        .map_err(|_| LanguageError::internal(d))?;
                    Ok((*slot, value))
                })
                .collect::<Result<_>>()?;
            rows.push(Raw {
                vars,
                evidence: evidence
                    .iter()
                    .map(|(ids, kinds)| Evidence(ids.value(i), kinds.value(i)))
                    .collect(),
                start: starts.value(i),
                end: (!ends.is_null(i)).then(|| ends.value(i)),
                trust: trust.value(i),
            });
        }
    }
    Ok(rows)
}
async fn decode(
    host: &OntoBase,
    session: &QuerySession,
    d: Dialect,
    ty: Datatype,
    value: &EncodedValue,
) -> Result<Cell> {
    let scale = match ty {
        Datatype::Decimal128 { scale } => {
            Some(DecimalScale::new(scale).map_err(|_| LanguageError::internal(d))?)
        }
        _ => None,
    };
    Ok(
        match (
            ty,
            Value::decode(value.as_bytes(), scale).map_err(|_| LanguageError::internal(d))?,
        ) {
            (Datatype::Node, Value::Node(n)) => Cell::Node(u64::from_be_bytes(n.to_be_bytes())),
            (Datatype::Int64, Value::Int64(n)) => Cell::Int(n),
            (Datatype::TimestampNs, Value::TimestampNs(n)) => Cell::Time(n.0),
            (Datatype::Float64, Value::Float64(n)) => Cell::float(n).ok_or_else(|| {
                LanguageError::new(
                    d,
                    "TypeError",
                    None,
                    "non-finite float is outside the JSON wire domain",
                )
            })?,
            (Datatype::Decimal128 { scale }, Value::Decimal128(v)) => {
                Cell::Decimal(Decimal(v.coefficient(), scale))
            }
            (Datatype::Bool, Value::Bool(v)) => Cell::Bool(v),
            (Datatype::Utf8, Value::ShortStr(s)) => Cell::Text(s.into()),
            (Datatype::Utf8, Value::DictRef(id)) => Cell::Text(
                host.storage()
                    .resolve_text(&session.context().snapshot.branch, id)
                    .await
                    .map_err(|e| LanguageError::backend(d, &e))?
                    .into(),
            ),
            _ => return Err(LanguageError::internal(d)),
        },
    )
}
async fn properties(
    host: &OntoBase,
    session: &QuerySession,
    plan: &Plan,
    base: &[Raw],
    budget: &mut Budget,
) -> Result<Lookup> {
    let d = budget.d;
    let mut keys = BTreeMap::new();
    for row in base {
        for attr in &plan.attributes {
            budget.visit(1)?;
            let key = (row.element(attr.owner, plan, d)?, attr.predicate);
            let (_, ranges) = keys.entry(key).or_insert_with(|| (attr.ty, Vec::new()));
            budget.hold(if ranges.is_empty() { 160 } else { 48 })?;
            ranges.push(
                ValidInterval::new(TimestampNs(row.start), row.end.map(TimestampNs))
                    .map_err(|_| LanguageError::internal(d))?,
            );
        }
    }
    let share = 2 * keys.len().max(1);
    let mut lookup = BTreeMap::new();
    for ((node, p), (ty, ranges)) in keys {
        let ranges = ValidInterval::union(ranges);
        let node =
            NodeId::from_be_bytes(node.to_be_bytes()).map_err(|_| LanguageError::internal(d))?;
        let pattern = Pattern {
            subject: Slot::Param(0),
            predicate: p,
            object: Slot::Var(0),
        };
        let raw = scan(
            session,
            &[pattern],
            &[EncodedValue::node(node)],
            share,
            budget,
        )
        .await?;
        let mut rows = Vec::new();
        for r in raw {
            // A property version outside every authorized base witness cannot
            // affect this result, even if its payload cannot be rendered as JSON.
            let first = ranges.partition_point(|s| s.end().is_some_and(|t| t.0 <= r.start));
            if ranges
                .get(first)
                .is_none_or(|s| r.end.is_some_and(|t| t <= s.start().0))
            {
                continue;
            }
            let encoded = r.vars.get(&0).ok_or_else(|| LanguageError::internal(d))?;
            // Resolve dictionary text only after the execution stream has applied
            // fact, proof and historical interval authorization.
            let value = decode(host, session, d, ty, encoded).await?;
            budget.hold(value.bytes() + size_of::<PropertyRow>())?;
            rows.push(PropertyRow {
                value,
                evidence: r.evidence[0],
                start: r.start,
                end: r.end,
                trust: r.trust,
            });
        }
        lookup.insert((u64::from_be_bytes(node.to_be_bytes()), p), rows);
    }
    Ok(lookup)
}
fn materialize(
    row: &Raw,
    plan: &Plan,
    lookup: &Lookup,
    budget: &mut Budget,
    out: &mut Vec<Row>,
) -> Result<()> {
    if plan
        .repeated_edges
        .iter()
        .any(|&(a, b)| row.evidence[a].0 != row.evidence[b].0)
    {
        return Ok(());
    }
    let d = budget.d;
    let mut cuts = BTreeSet::from([row.start]);
    let mut props = Vec::new();
    for a in &plan.attributes {
        let owner = row.element(a.owner, plan, d)?;
        let values = lookup
            .get(&(owner, a.predicate))
            .ok_or_else(|| LanguageError::internal(d))?;
        props.push(values);
        for p in values {
            budget.visit(1)?;
            for cut in [Some(p.start), p.end].into_iter().flatten() {
                if cut > row.start && row.end.is_none_or(|end| cut < end) {
                    cuts.insert(cut);
                }
            }
        }
    }
    let mut cuts = cuts.into_iter().peekable();
    while let Some(start) = cuts.next() {
        let end = cuts.peek().copied().or(row.end);
        let mut evidence = row.evidence.clone();
        let mut trust = row.trust;
        let mut active = Vec::new();
        for property in &props {
            let mut cell = Cell::Null;
            for p in *property {
                budget.visit(1)?;
                if p.start <= start && p.end.is_none_or(|t| start < t) {
                    if cell != Cell::Null && cell != p.value {
                        return Err(LanguageError::new(
                            d,
                            "CardinalityError",
                            None,
                            "multiple visible values for a scalar property",
                        ));
                    }
                    cell = p.value.clone();
                    trust = trust.max(p.trust);
                    evidence.push(p.evidence);
                }
            }
            active.push(cell);
        }
        let eval = |source: Source| -> Result<Cell> {
            match source {
                Source::Element(elem) => row.element(elem, plan, d).map(Cell::Node),
                Source::Property(i) => Ok(active[i].clone()),
            }
        };
        let mut include = true;
        for check in &plan.checks {
            let (a, b) = match check {
                Check::Fields(a, b) => (eval(*a)?, eval(*b)?),
                Check::Value(a, b) => (eval(*a)?, b.clone()),
            };
            if a == Cell::Null || b == Cell::Null || a != b {
                include = false;
                break;
            }
        }
        if include {
            let values = plan
                .columns
                .iter()
                .map(|(_, s)| eval(*s))
                .collect::<Result<Vec<_>>>()?;
            budget.visit(1)?;
            // Account for the typed row and its public JSON representation.
            budget.hold(
                256 + values.iter().map(Cell::bytes).sum::<usize>() * 2 + evidence.len() * 128,
            )?;
            if out.len() == budget.options.max_rows {
                return Err(LanguageError::budget(d, "result rows"));
            }
            out.push(Row {
                values,
                start,
                end,
                evidence,
                trust,
            });
        }
    }
    Ok(())
}
pub(super) async fn execute(
    host: &OntoBase,
    session: &QuerySession,
    d: Dialect,
    plan: Plan,
    options: JoinOptions,
    start: Instant,
) -> Result<QueryResult> {
    if plan.limit == Some(0) {
        return Ok(QueryResult {
            columns: plan.columns.into_iter().map(|(name, _)| name).collect(),
            rows: Vec::new(),
        });
    }
    let mut budget = Budget::new(d, options, start);
    let share = if plan.attributes.is_empty() { 1 } else { 2 };
    let base = if let Some(reach) = &plan.reach {
        reach::scan_paths(session, &plan, reach, share, &mut budget).await?
    } else {
        scan(session, &plan.patterns, &plan.params, share, &mut budget).await?
    };
    let lookup = properties(host, session, &plan, &base, &mut budget).await?;
    let mut rows = Vec::new();
    for row in &base {
        materialize(row, &plan, &lookup, &mut budget, &mut rows)?;
    }
    let n = rows.len();
    if n > 1 {
        budget.visit(n.saturating_mul(n.ilog2() as usize + 1))?;
    }
    rows.sort_unstable_by(|a, b| {
        for &(index, desc) in &plan.order {
            let cmp = a.values[index].cmp(&b.values[index]);
            if cmp != Ordering::Equal {
                return if desc { cmp.reverse() } else { cmp };
            }
        }
        a.cmp(b)
    });
    if let Some(limit) = plan.limit {
        rows.truncate(limit);
    }
    let rows = rows
        .into_iter()
        .map(|r| {
            let witnesses = r
                .evidence
                .iter()
                .map(|w| {
                    Ok(Witness {
                        fact_id: format!("{:016x}", w.0),
                        kind: match w.1 {
                            0 => "Stated",
                            1 => "Inferred",
                            _ => return Err(LanguageError::internal(d)),
                        },
                    })
                })
                .collect::<Result<_>>()?;
            let trust = match r.trust {
                0 => "system_verified",
                1 => "user_direct",
                2 => "external_untrusted",
                _ => return Err(LanguageError::internal(d)),
            };
            Ok(QueryRow {
                values: r
                    .values
                    .iter()
                    .map(|value| value.json(d))
                    .collect::<Result<_>>()?,
                witnesses,
                valid_start_ns: r.start.to_string(),
                valid_end_ns: r.end.map(|n| n.to_string()),
                trust,
            })
        })
        .collect::<Result<_>>()?;
    budget.visit(0)?;
    Ok(QueryResult {
        columns: plan.columns.into_iter().map(|(name, _)| name).collect(),
        rows,
    })
}
