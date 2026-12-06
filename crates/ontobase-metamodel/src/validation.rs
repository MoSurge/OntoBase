//! Incremental SHACL evaluation over an immutable transaction snapshot and a
//! candidate write batch. Only the incident SPO/OSP lists reached by a shape
//! are read. Reads at different business times share those lists.
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    future::poll_fn,
    ops::Bound,
};

use ontobase_id::{ConceptId, Value};
use ontobase_traits::{
    ChangeKind, EncodedValue, Error, FactChange, FactKind, FactStream, NodeId, OspRange, PredId,
    SnapshotView, SpoKey, SpoRange, StorageBackend, TimestampNs, ValidInterval, WriteBatch,
};
use thiserror::Error;

use crate::{
    CompiledOntology, Datatype, Literal, NodeShape, PathStep, PropertyShape, shacl::Violation,
};

/// Work includes input changes, index rows, path expansions and business-time slices.
#[derive(Clone, Copy, Debug)]
pub struct ValidationBudget {
    pub max_work: usize,
    pub max_path_steps: usize,
}
impl Default for ValidationBudget {
    fn default() -> Self {
        Self {
            max_work: 1_000_000,
            max_path_steps: 32,
        }
    }
}

#[derive(Debug, Error)]
pub enum ValidationError {
    #[error(transparent)]
    Storage(#[from] Error),
    #[error("SHACL neighborhood or path budget exhausted")]
    BudgetExceeded,
    #[error("invalid SHACL definition or value: {0}")]
    InvalidShape(String),
}
type Result<T> = std::result::Result<T, ValidationError>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Scan {
    Out(NodeId),
    In(EncodedValue),
}

#[derive(Clone, Copy)]
enum Side {
    Before,
    After,
}

// Separate interval starts and fact kinds until the final projection to RDF terms.
#[derive(Clone, Copy, Debug, Default)]
struct Intervals {
    before: Option<ValidInterval>,
    after: Option<ValidInterval>,
}

struct Row {
    predicate: u32,
    other: EncodedValue,
    intervals: Intervals,
}

impl Row {
    fn visible(&self, side: Side, time: TimestampNs) -> bool {
        let interval = match side {
            Side::Before => self.intervals.before,
            Side::After => self.intervals.after,
        };
        interval.is_some_and(|v| v.start() <= time && v.end().is_none_or(|e| time < e))
    }
}

struct Graph<'a> {
    rdf_edits: bool,
    storage: &'a dyn StorageBackend,
    texts: Option<&'a BTreeMap<u64, String>>,
    reader: Option<(&'a ontobase_traits::AuthContext, Visibility<'a>)>,
    view: SnapshotView,
    edits: BTreeMap<Scan, Vec<&'a FactChange>>,
    lists: BTreeMap<Scan, Vec<Row>>,
    inline_by_id: BTreeMap<u64, Option<EncodedValue>>,
    id_by_inline: BTreeMap<EncodedValue, Option<u64>>,
    // Loading a path can discover an earlier or later boundary. Evaluate it
    // once, including boundaries of the prior version of a shortened interval.
    times: BTreeSet<TimestampNs>,
    all_times: bool,
    remaining: usize,
    /// Set only when evaluating action preconditions. Bound the scope of the
    /// evidence and propagate taint for the authorized inputs consulted.
    precondition_roles: Option<BTreeSet<u32>>,
    trust: ontobase_traits::TrustTier,
}

#[derive(Clone, Copy)]
enum Visibility<'a> {
    Policy(&'a dyn ontobase_traits::SecurityEvaluator),
    Evidence(&'a dyn ontobase_traits::QueryEvidence),
    /// Trusted integrity pass. Its evidence and diagnostics never leave the host.
    CompleteStated,
}

fn node(term: EncodedValue) -> Option<NodeId> {
    match term.decode(None) {
        Ok(Value::Node(n)) => Some(n),
        _ => None,
    }
}
fn work(remaining: &mut usize, units: usize) -> Result<()> {
    *remaining = remaining
        .checked_sub(units)
        .ok_or(ValidationError::BudgetExceeded)?;
    Ok(())
}

impl<'a> Graph<'a> {
    async fn stream(&self, scan: Scan, kind: FactKind) -> Result<FactStream> {
        match scan {
            Scan::Out(subject) => {
                let first = ConceptId::new(0, 0)
                    .map_err(|e| ValidationError::InvalidShape(e.to_string()))?;
                let bound = |predicate, object| {
                    Bound::Included(SpoKey {
                        kind,
                        subject,
                        predicate: PredId::new(predicate),
                        object,
                    })
                };
                let range = SpoRange {
                    start: bound(0, EncodedValue::node(NodeId::Concept(first))),
                    end: bound(u32::MAX, EncodedValue::dict_ref(u64::MAX)),
                };
                Ok(self.storage.scan_spo(range, self.view.clone()).await?)
            }
            Scan::In(object) => Ok(self
                .storage
                .scan_osp(
                    OspRange {
                        kind,
                        object,
                        start: Bound::Unbounded,
                        end: Bound::Unbounded,
                    },
                    self.view.clone(),
                )
                .await?),
        }
    }

    async fn load(&mut self, scan: Scan) -> Result<()> {
        if self.lists.contains_key(&scan) {
            return Ok(());
        }
        let mut versions = BTreeMap::new();
        for kind in [FactKind::Stated, FactKind::Inferred] {
            if self.reader.is_some() && kind == FactKind::Inferred {
                continue;
            }
            let mut stream = self.stream(scan, kind).await?;
            while let Some(row) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
                work(&mut self.remaining, 1)?;
                let fact = row?.fact;
                if self
                    .precondition_roles
                    .as_ref()
                    .is_some_and(|roles| !roles.contains(&fact.predicate.get()))
                {
                    continue;
                }
                if let Some((ctx, security)) = self.reader {
                    if fact.handle.tenant != ctx.snapshot.branch.tenant {
                        return Err(Error::PermissionDenied.into());
                    }
                    let allowed = match security {
                        Visibility::Policy(policy) => policy
                            .filter_facts(ctx, std::slice::from_ref(&fact.handle))
                            .await?
                            .contains(0),
                        Visibility::Evidence(evidence) => evidence
                            .allowed(ctx, std::slice::from_ref(&fact))
                            .await?
                            .contains(0),
                        Visibility::CompleteStated => true,
                    };
                    if !allowed {
                        continue;
                    }
                    self.trust = self.trust.combine(fact.handle.trust);
                }
                let other = match scan {
                    Scan::Out(_) => fact.object,
                    Scan::In(_) => EncodedValue::node(fact.subject),
                };
                let member = if kind == FactKind::Stated && self.edits.contains_key(&scan) {
                    match self
                        .storage
                        .rdf_members(&self.view, &[fact.handle.id])
                        .await
                    {
                        Ok(rows) if rows.len() == 1 => {
                            rows[0].as_ref().map(|m| m.change.fact.handle.id)
                        }
                        Err(Error::Unsupported {
                            operation: "RDF member lookup",
                        }) if !self.rdf_edits => None,
                        Err(e) => return Err(e.into()),
                        Ok(_) => return Err(Error::PermissionDenied.into()),
                    }
                } else {
                    Some(fact.handle.id)
                };
                versions.insert(
                    (
                        kind as u8,
                        fact.predicate.get(),
                        other,
                        fact.valid.start(),
                        member,
                    ),
                    Intervals {
                        before: Some(fact.valid),
                        after: Some(fact.valid),
                    },
                );
            }
        }
        for edit in self.edits.get(&scan).into_iter().flatten() {
            let fact = &edit.fact;
            let other = match scan {
                Scan::Out(_) => fact.object,
                Scan::In(_) => EncodedValue::node(fact.subject),
            };
            let interval = versions
                .entry((
                    fact.handle.kind as u8,
                    fact.predicate.get(),
                    other,
                    fact.valid.start(),
                    self.rdf_edits.then_some(fact.handle.id),
                ))
                .or_default();
            interval.after = (edit.kind == ChangeKind::Insert).then_some(fact.valid);
        }
        let mut rows = Vec::with_capacity(versions.len());
        for ((_, predicate, other, _, _), intervals) in versions {
            if self.all_times {
                for interval in [intervals.before, intervals.after].into_iter().flatten() {
                    self.times.insert(interval.start());
                    if let Some(end) = interval.end() {
                        self.times.insert(end);
                    }
                }
            }
            rows.push(Row {
                predicate,
                other,
                intervals,
            });
        }
        self.lists.insert(scan, rows);
        Ok(())
    }

    async fn adjacent(&mut self, scan: Scan) -> Result<&[Row]> {
        self.load(scan).await?;
        let rows = self
            .lists
            .get(&scan)
            .ok_or_else(|| ValidationError::InvalidShape("missing neighborhood".into()))?;
        work(&mut self.remaining, rows.len().saturating_add(1))?;
        Ok(rows)
    }

    async fn inline_for_id(&mut self, id: u64) -> Result<Option<EncodedValue>> {
        if let Some(&cached) = self.inline_by_id.get(&id) {
            return Ok(cached);
        }
        work(&mut self.remaining, 1)?;
        let text = self.text_for_id(id).await?;
        work(&mut self.remaining, text.len() / 64)?;
        let inline = EncodedValue::inline_text(&text);
        if let Some(term) = inline {
            self.id_by_inline.insert(term, Some(id));
        }
        self.inline_by_id.insert(id, inline);
        Ok(inline)
    }

    async fn text_for_id(&self, id: u64) -> Result<String> {
        match self.texts.and_then(|texts| texts.get(&id)) {
            Some(s) => Ok(s.clone()),
            None => Ok(self.storage.resolve_text(&self.view.branch, id).await?),
        }
    }

    async fn id_for_inline(&mut self, term: EncodedValue) -> Result<Option<u64>> {
        if let Some(&cached) = self.id_by_inline.get(&term) {
            return Ok(cached);
        }
        let Ok(Value::ShortStr(text)) = term.decode(None) else {
            return Ok(None);
        };
        work(&mut self.remaining, 1)?;
        let id = self.storage.lookup_text_id(&self.view.branch, text).await?;
        if let Some(id) = id {
            self.inline_by_id.insert(id, Some(term));
        }
        self.id_by_inline.insert(term, id);
        Ok(id)
    }

    async fn alias(&mut self, term: EncodedValue) -> Result<Option<EncodedValue>> {
        match term.decode(None) {
            Ok(Value::ShortStr(_)) => {
                Ok(self.id_for_inline(term).await?.map(EncodedValue::dict_ref))
            }
            Ok(Value::DictRef(id)) => self.inline_for_id(id).await,
            _ => Ok(None),
        }
    }

    // A single RDF term can occur physically as inline UTF-8 and as a dictionary
    // reference. Canonicalize only when the two forms coexist in this projection.
    async fn unify_texts(
        &mut self,
        before: &mut BTreeSet<EncodedValue>,
        after: &mut BTreeSet<EncodedValue>,
    ) -> Result<()> {
        let mut shorts = Vec::new();
        let mut ids = Vec::new();
        for &term in before.union(after) {
            match term.decode(None) {
                Ok(Value::ShortStr(_)) => shorts.push(term),
                Ok(Value::DictRef(id)) => ids.push(id),
                _ => {}
            }
        }
        if shorts.is_empty() || ids.is_empty() {
            return Ok(());
        }
        let mut replace = |id: u64, inline| {
            let raw = EncodedValue::dict_ref(id);
            if before.remove(&raw) {
                before.insert(inline);
            }
            if after.remove(&raw) {
                after.insert(inline);
            }
        };
        // Look up short candidates by fingerprint when there are many references.
        // Legacy backends that only resolve IDs can still project a forward path.
        if shorts.len() < ids.len() {
            let mut complete = true;
            for &term in &shorts {
                match self.id_for_inline(term).await {
                    Ok(Some(id)) => replace(id, term),
                    Ok(None) => {}
                    Err(ValidationError::Storage(Error::Unsupported { .. })) => {
                        complete = false;
                        break;
                    }
                    Err(error) => return Err(error),
                }
            }
            if complete {
                return Ok(());
            }
        }
        for id in ids {
            if let Some(inline) = self.inline_for_id(id).await?
                && shorts.binary_search(&inline).is_ok()
            {
                replace(id, inline);
            }
        }
        Ok(())
    }
    async fn follow(
        &mut self,
        start: EncodedValue,
        steps: &[PathStep],
        backwards: bool,
        time: TimestampNs,
        side: Side,
    ) -> Result<BTreeSet<EncodedValue>> {
        let mut frontier = BTreeSet::from([start]);
        for (i, &forward) in steps.iter().enumerate() {
            let step = if backwards {
                steps[steps.len() - 1 - i].reverse()
            } else {
                forward
            };
            let mut next = BTreeSet::new();
            for term in frontier {
                let scans = match step {
                    PathStep::Forward(_) => {
                        let Some(n) = node(term) else { continue };
                        [Some(Scan::Out(n)), None]
                    }
                    PathStep::Inverse(_) => {
                        [Some(Scan::In(term)), self.alias(term).await?.map(Scan::In)]
                    }
                };
                for scan in scans.into_iter().flatten() {
                    for row in self.adjacent(scan).await? {
                        if row.predicate == step.predicate() && row.visible(side, time) {
                            next.insert(row.other);
                        }
                    }
                }
            }
            frontier = next;
            if frontier.is_empty() {
                break;
            }
        }
        Ok(frontier)
    }

    async fn is_instance(
        &mut self,
        model: &CompiledOntology,
        term: EncodedValue,
        classes: &[u64],
        time: TimestampNs,
    ) -> Result<bool> {
        let Some(n) = node(term) else {
            return Ok(false);
        };
        let type_predicate = model.definition().abox.type_predicate;
        let types = self
            .adjacent(Scan::Out(n))
            .await?
            .iter()
            .filter(|r| r.predicate == type_predicate && r.visible(Side::After, time))
            .filter_map(|r| match node(r.other) {
                Some(NodeId::Concept(c)) => Some(u64::from_be_bytes(c.to_be_bytes())),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        for actual in types {
            work(&mut self.remaining, classes.len())?;
            if classes
                .iter()
                .any(|&wanted| model.classes().is_subtype(actual, wanted))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
    async fn literal(&mut self, term: EncodedValue) -> Result<Literal> {
        Ok(
            match term
                .decode(None)
                .map_err(|e| ValidationError::InvalidShape(e.to_string()))?
            {
                Value::Node(n) => Literal::Node(u64::from_be_bytes(n.to_be_bytes())),
                Value::Int64(n) => Literal::Int64(n),
                Value::Float64(n) => Literal::Float64(n),
                Value::TimestampNs(n) => Literal::TimestampNs(n.0),
                Value::Decimal128(n) => Literal::Decimal128(n.coefficient().to_string()),
                Value::Bool(b) => Literal::Bool(b),
                Value::ShortStr(s) => Literal::Utf8(s.into()),
                Value::DictRef(id) => {
                    let s = self.text_for_id(id).await?;
                    work(&mut self.remaining, 1 + s.len() / 64)?;
                    Literal::Utf8(s)
                }
            },
        )
    }
}

type Triple = (NodeId, u32, EncodedValue);

/// Find candidate focus nodes by walking the prefix *backwards* from each
/// changed path step. Both versions matter for a batch of connected deletions.
async fn affected(
    graph: &mut Graph<'_>,
    shape: &NodeShape,
    changed: &[Triple],
    type_predicate: u32,
    time: TimestampNs,
) -> Result<BTreeSet<NodeId>> {
    let mut focus = BTreeSet::new();
    work(&mut graph.remaining, changed.len())?;
    for &(s, p, o) in changed {
        focus.insert(s);
        for prop in &shape.properties {
            work(&mut graph.remaining, prop.path.len().saturating_add(1))?;
            for (i, step) in prop.path.iter().enumerate() {
                if step.predicate() != p {
                    continue;
                }
                let origin = match step {
                    PathStep::Forward(_) => EncodedValue::node(s),
                    PathStep::Inverse(_) => o,
                };
                for side in [Side::Before, Side::After] {
                    focus.extend(
                        graph
                            .follow(origin, &prop.path[..i], true, time, side)
                            .await?
                            .into_iter()
                            .filter_map(node),
                    );
                }
            }
            if p == type_predicate && prop.class.is_some() {
                for side in [Side::Before, Side::After] {
                    focus.extend(
                        graph
                            .follow(EncodedValue::node(s), &prop.path, true, time, side)
                            .await?
                            .into_iter()
                            .filter_map(node),
                    );
                }
            }
        }
    }
    Ok(focus)
}

fn type_matches(expected: &Datatype, value: Value<'_>, declared: Option<&Datatype>) -> bool {
    match (expected, value) {
        (Datatype::Decimal128 { .. }, Value::Decimal128(_)) => Some(expected) == declared,
        (Datatype::Node, Value::Node(_))
        | (Datatype::Int64, Value::Int64(_))
        | (Datatype::Float64, Value::Float64(_))
        | (Datatype::TimestampNs, Value::TimestampNs(_))
        | (Datatype::Bool, Value::Bool(_))
        | (Datatype::Utf8, Value::ShortStr(_) | Value::DictRef(_)) => true,
        _ => false,
    }
}

fn violation(
    n: NodeId,
    shape: &NodeShape,
    path: &[PathStep],
    constraint: &str,
    message: &str,
) -> Violation {
    Violation {
        focus_node: n,
        shape_id: shape.id.clone(),
        path: path.iter().map(|s| s.label()).collect(),
        constraint: constraint.into(),
        message: message.into(),
    }
}

async fn check_property(
    graph: &mut Graph<'_>,
    model: &CompiledOntology,
    n: NodeId,
    shape: &NodeShape,
    prop: &PropertyShape,
    time: TimestampNs,
    report: &mut BTreeSet<Violation>,
) -> Result<()> {
    let mut terms = graph
        .follow(EncodedValue::node(n), &prop.path, false, time, Side::After)
        .await?;
    graph.unify_texts(&mut BTreeSet::new(), &mut terms).await?;
    let mut fail = |constraint, message| {
        report.insert(violation(n, shape, &prop.path, constraint, message));
    };
    if prop.min_count.is_some_and(|m| terms.len() < m as usize) {
        fail("minCount", "Too few distinct values on this path");
    }
    if prop.max_count.is_some_and(|m| terms.len() > m as usize) {
        fail("maxCount", "Too many distinct values on this path");
    }
    let declared = prop
        .path
        .last()
        .and_then(|s| model.definition().tbox.predicates.get(&s.predicate()))
        .map(|p| &p.datatype);
    for term in terms {
        if let Some(expected) = &prop.datatype {
            let actual = term
                .decode(None)
                .map_err(|e| ValidationError::InvalidShape(e.to_string()))?;
            if !type_matches(expected, actual, declared) {
                fail("datatype", "Value has the wrong datatype");
            }
        }
        if let Some(class) = prop.class
            && !graph.is_instance(model, term, &[class], time).await?
        {
            fail("class", "Value is outside the required class");
        }
        if prop.pattern.is_none()
            && prop.allowed_values.is_none()
            && prop.min_inclusive.is_none()
            && prop.max_inclusive.is_none()
        {
            continue;
        }
        let value = graph.literal(term).await?;
        if let Some(bounds) = &prop.min_inclusive
            && !value.compare(bounds).is_some_and(Ordering::is_ge)
        {
            fail(
                "minInclusive",
                "Value is outside the lower bound or incomparable",
            );
        }
        if let Some(bounds) = &prop.max_inclusive
            && !value.compare(bounds).is_some_and(Ordering::is_le)
        {
            fail(
                "maxInclusive",
                "Value is outside the upper bound or incomparable",
            );
        }
        if let Some(allowed) = &prop.allowed_values {
            work(&mut graph.remaining, allowed.len())?;
            if !allowed.contains(&value) {
                fail("in", "Value is outside the enumeration");
            }
        }
        if let Some(source) = &prop.pattern {
            let re = model
                .pattern(source)
                .ok_or_else(|| ValidationError::InvalidShape("uncompiled pattern".into()))?;
            if !matches!(&value,Literal::Utf8(s) if re.is_match(s)) {
                fail("pattern", "Text does not match the required pattern");
            }
        }
    }
    Ok(())
}

async fn check_focus(
    graph: &mut Graph<'_>,
    model: &CompiledOntology,
    shape: &NodeShape,
    n: NodeId,
    time: TimestampNs,
    report: &mut BTreeSet<Violation>,
) -> Result<()> {
    work(&mut graph.remaining, shape.target_nodes.len())?;
    if !shape
        .target_nodes
        .contains(&u64::from_be_bytes(n.to_be_bytes()))
        && (shape.target_classes.is_empty()
            || !graph
                .is_instance(model, EncodedValue::node(n), &shape.target_classes, time)
                .await?)
    {
        return Ok(());
    }
    check_constraints(graph, model, shape, n, time, report).await
}

async fn check_constraints(
    graph: &mut Graph<'_>,
    model: &CompiledOntology,
    shape: &NodeShape,
    n: NodeId,
    time: TimestampNs,
    report: &mut BTreeSet<Violation>,
) -> Result<()> {
    if shape.closed {
        work(
            &mut graph.remaining,
            shape
                .ignored_predicates
                .len()
                .saturating_add(shape.properties.len()),
        )?;
        let mut allowed: BTreeSet<u32> = shape.ignored_predicates.iter().copied().collect();
        for prop in &shape.properties {
            if let [PathStep::Forward(p)] = prop.path.as_slice() {
                allowed.insert(*p);
            }
        }
        for row in graph.adjacent(Scan::Out(n)).await? {
            if row.visible(Side::After, time) && !allowed.contains(&row.predicate) {
                report.insert(violation(
                    n,
                    shape,
                    &[PathStep::Forward(row.predicate)],
                    "closed",
                    "Predicate is not allowed on this closed shape",
                ));
            }
        }
    }
    for prop in &shape.properties {
        check_property(graph, model, n, shape, prop, time, report).await?;
    }
    Ok(())
}

/// Check the input class and all explicitly declared precondition shapes on
/// this particular focus, even when its ID is outside a shape's discovery
/// targets. Only point-authorized Stated evidence can justify a precondition.
/// The complete Stated graph can veto a shape whose maxCount, closed set, or
/// other universal constraint fails because a value was invisible to the caller.
pub async fn check_action_preconditions(
    model: &CompiledOntology,
    storage: &dyn StorageBackend,
    ctx: &ontobase_traits::AuthContext,
    evidence: &dyn ontobase_traits::QueryEvidence,
    action: &crate::ActionContract,
    focus: NodeId,
    budget: ValidationBudget,
) -> Result<ontobase_traits::TrustTier> {
    let time = ctx.snapshot.valid_at.ok_or_else(|| Error::InvalidInput {
        field: "action valid_at",
        reason: "requires a business instant".into(),
    })?;
    let mut roles = BTreeSet::from([model.definition().abox.type_predicate]);
    let mut shapes = Vec::new();
    let mut remaining = budget.max_work;
    let mut closed = false;
    for id in &action.preconditions {
        let source = &model.definition().cbox.shapes;
        work(&mut remaining, source.len())?;
        let shape = source
            .iter()
            .find(|s| s.id == *id)
            .ok_or_else(|| ValidationError::InvalidShape("unknown precondition".into()))?;
        closed |= shape.closed;
        for prop in &shape.properties {
            if prop.path.len() > budget.max_path_steps {
                return Err(ValidationError::BudgetExceeded);
            }
            work(&mut remaining, prop.path.len())?;
            roles.extend(prop.path.iter().copied().map(PathStep::predicate));
        }
        shapes.push(shape);
    }
    let mut graph = Graph {
        rdf_edits: false,
        storage,
        texts: None,
        reader: Some((ctx, Visibility::Evidence(evidence))),
        view: ctx.snapshot.clone(),
        edits: BTreeMap::new(),
        lists: BTreeMap::new(),
        inline_by_id: BTreeMap::new(),
        id_by_inline: BTreeMap::new(),
        times: BTreeSet::new(),
        all_times: false,
        remaining,
        precondition_roles: (!closed).then_some(roles),
        trust: ontobase_traits::TrustTier::SystemVerified,
    };
    if !graph
        .is_instance(
            model,
            EncodedValue::node(focus),
            &[action.input_class],
            time,
        )
        .await?
    {
        return Err(Error::PermissionDenied.into());
    }
    let mut report = BTreeSet::new();
    for shape in &shapes {
        check_constraints(&mut graph, model, shape, focus, time, &mut report).await?;
    }
    if !report.is_empty() {
        return Err(Error::ConstraintViolations {
            violations: report.into_iter().collect(),
        }
        .into());
    }
    let trust = graph.trust;
    if !shapes.is_empty() {
        storage
            .check_stated_snapshot_readonly(&ctx.snapshot)
            .await?;
        graph.reader = Some((ctx, Visibility::CompleteStated));
        // Reusing authorized adjacency lists would hide precisely the values
        // this pass must check. Keep the remaining budget and dictionary cache.
        graph.lists.clear();
        for shape in shapes {
            match check_constraints(&mut graph, model, shape, focus, time, &mut report).await {
                Ok(()) if report.is_empty() => {}
                Err(ValidationError::BudgetExceeded) => {
                    return Err(ValidationError::BudgetExceeded);
                }
                Err(ValidationError::Storage(
                    error @ (Error::Timeout { .. } | Error::Cancelled { .. }),
                )) => return Err(error.into()),
                // Full-graph diagnostics can mention private focus nodes,
                // property paths, dictionary references or fact existence.
                _ => return Err(Error::PermissionDenied.into()),
            }
        }
    }
    Ok(trust)
}

/// Evaluate the affected SHACL targets in the candidate graph. A point view
/// checks one business time. A history view checks each interval boundary at
/// which the truth of a reachable path or a target can change. The caller
/// must CAS the validated branch head when committing.
pub async fn validate_batch(
    model: &CompiledOntology,
    storage: &dyn StorageBackend,
    view: &SnapshotView,
    writes: &WriteBatch,
    budget: ValidationBudget,
) -> Result<Vec<Violation>> {
    validate(model, storage, view, writes, budget, None, (None, false))
        .await
        .map(|(report, _, _)| report)
}

/// Validate the complete candidate graph using transaction-local dictionary assignments.
pub async fn validate_batch_with_texts(
    model: &CompiledOntology,
    storage: &dyn StorageBackend,
    view: &SnapshotView,
    writes: &WriteBatch,
    budget: ValidationBudget,
    texts: Option<&BTreeMap<u64, String>>,
) -> Result<Vec<Violation>> {
    validate(model, storage, view, writes, budget, None, (texts, false))
        .await
        .map(|(report, _, _)| report)
}

/// Validate edits to independent source members. Each member can be withdrawn
/// without removing a different source at the same typed slot.
pub async fn validate_rdf_members(
    model: &CompiledOntology,
    storage: &dyn StorageBackend,
    view: &SnapshotView,
    writes: &WriteBatch,
    budget: ValidationBudget,
    texts: Option<&BTreeMap<u64, String>>,
) -> Result<Vec<Violation>> {
    validate(model, storage, view, writes, budget, None, (texts, true))
        .await
        .map(|(report, _, _)| report)
}

/// Validate a hypothetical edit against the caller's visible explicit graph.
/// Historical materialized conclusions may depend on an assertion being
/// withdrawn by the hypothesis, so they cannot serve as SHACL input here.
/// Returns the consumed work units as well as the report so the caller can
/// charge validation and evaluation against one request budget.
pub async fn validate_stated_batch(
    model: &CompiledOntology,
    storage: &dyn StorageBackend,
    ctx: &ontobase_traits::AuthContext,
    security: &dyn ontobase_traits::SecurityEvaluator,
    writes: &WriteBatch,
    budget: ValidationBudget,
) -> Result<(Vec<Violation>, usize)> {
    validate_stated_with_texts(
        model,
        storage,
        ctx,
        security,
        writes,
        budget,
        &BTreeMap::new(),
    )
    .await
    .map(|(r, w, _)| (r, w))
}

pub async fn validate_stated_with_texts(
    model: &CompiledOntology,
    storage: &dyn StorageBackend,
    ctx: &ontobase_traits::AuthContext,
    security: &dyn ontobase_traits::SecurityEvaluator,
    writes: &WriteBatch,
    budget: ValidationBudget,
    texts: &BTreeMap<u64, String>,
) -> Result<(Vec<Violation>, usize, ontobase_traits::TrustTier)> {
    validate(
        model,
        storage,
        &ctx.snapshot,
        writes,
        budget,
        Some((ctx, security)),
        (Some(texts), false),
    )
    .await
}

async fn validate(
    model: &CompiledOntology,
    storage: &dyn StorageBackend,
    view: &SnapshotView,
    writes: &WriteBatch,
    budget: ValidationBudget,
    reader: Option<(
        &ontobase_traits::AuthContext,
        &dyn ontobase_traits::SecurityEvaluator,
    )>,
    (texts, rdf_edits): (Option<&BTreeMap<u64, String>>, bool),
) -> Result<(Vec<Violation>, usize, ontobase_traits::TrustTier)> {
    let shapes = &model.definition().cbox.shapes;
    if shapes.is_empty() || writes.changes.is_empty() {
        return Ok((Vec::new(), 0, ontobase_traits::TrustTier::SystemVerified));
    }
    let mut remaining = budget.max_work;
    work(&mut remaining, shapes.len())?;
    for shape in shapes {
        work(&mut remaining, shape.properties.len())?;
        if shape
            .properties
            .iter()
            .any(|p| p.path.len() > budget.max_path_steps)
        {
            return Err(ValidationError::BudgetExceeded);
        }
    }
    let mut graph = Graph {
        rdf_edits,
        storage,
        texts,
        reader: reader.map(|(ctx, policy)| (ctx, Visibility::Policy(policy))),
        view: view.clone(),
        edits: BTreeMap::new(),
        lists: BTreeMap::new(),
        inline_by_id: BTreeMap::new(),
        id_by_inline: BTreeMap::new(),
        times: view.valid_at.into_iter().collect(),
        all_times: view.valid_at.is_none(),
        precondition_roles: None,
        trust: ontobase_traits::TrustTier::SystemVerified,
        remaining,
    };
    let mut subjects = BTreeSet::new();
    for edit in &writes.changes {
        work(&mut graph.remaining, 1)?;
        let fact = &edit.fact;
        if fact.handle.tenant != view.branch.tenant {
            return Err(Error::PermissionDenied.into());
        }
        subjects.insert(fact.subject);
        graph
            .edits
            .entry(Scan::Out(fact.subject))
            .or_default()
            .push(edit);
        graph
            .edits
            .entry(Scan::In(fact.object))
            .or_default()
            .push(edit);
    }
    for &subject in &subjects {
        graph.load(Scan::Out(subject)).await?;
    }
    let mut report = BTreeSet::new();
    let mut visited = BTreeSet::new();
    while let Some(time) = graph.times.pop_first() {
        if !visited.insert(time) {
            continue;
        }
        work(&mut graph.remaining, 1)?;
        let mut changed = Vec::new();
        for &subject in &subjects {
            let mut predicates = BTreeMap::new();
            for row in graph.adjacent(Scan::Out(subject)).await? {
                let (before, after) = predicates
                    .entry(row.predicate)
                    .or_insert_with(|| (BTreeSet::new(), BTreeSet::new()));
                if row.visible(Side::Before, time) {
                    before.insert(row.other);
                }
                if row.visible(Side::After, time) {
                    after.insert(row.other);
                }
            }
            for (p, (mut before, mut after)) in predicates {
                if before != after {
                    graph.unify_texts(&mut before, &mut after).await?;
                    changed.extend(
                        before
                            .symmetric_difference(&after)
                            .map(|&o| (subject, p, o)),
                    );
                }
            }
        }
        if changed.is_empty() {
            continue;
        }
        for shape in shapes {
            for focus in affected(
                &mut graph,
                shape,
                &changed,
                model.definition().abox.type_predicate,
                time,
            )
            .await?
            {
                check_focus(&mut graph, model, shape, focus, time, &mut report).await?;
            }
        }
    }
    Ok((
        report.into_iter().collect(),
        budget.max_work - graph.remaining,
        graph.trust,
    ))
}
