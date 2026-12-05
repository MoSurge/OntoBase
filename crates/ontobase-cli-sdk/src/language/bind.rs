use super::{
    Dialect, LanguageError, Result, Span,
    parser::*,
    scalar::{Cell, parameter},
};
use ontobase_id::{EncodedValue, NodeId, PredId};
use ontobase_metamodel::{Datatype, OntologyDefinition, PathStep};
use ontobase_query::planner::{MAX_ATOMS, Pattern, Slot};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum ElementRef {
    Node(u8),
    Edge(usize),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Source {
    Element(ElementRef),
    Property(usize),
}
#[derive(Clone, Copy)]
pub(super) struct Attribute {
    pub owner: ElementRef,
    pub predicate: PredId,
    pub ty: Datatype,
}
pub(super) enum Check {
    Value(Source, Cell),
    Fields(Source, Source),
}
pub(super) struct Plan {
    pub patterns: Vec<Pattern>,
    pub params: Vec<EncodedValue>,
    pub constants: BTreeMap<u8, u64>,
    pub repeated_edges: Vec<(usize, usize)>,
    pub attributes: Vec<Attribute>,
    pub checks: Vec<Check>,
    pub columns: Vec<(String, Source)>,
    pub order: Vec<(usize, bool)>,
    pub limit: Option<usize>,
    pub reach: Option<Reach>,
}
pub(super) struct Reach {
    pub index: usize,
    pub endpoints: [u8; 2],
    pub anchor: u8,
    pub min: u8,
    pub max: u8,
    pub declared: BTreeSet<PredId>,
}
struct Binder<'a> {
    d: Dialect,
    model: &'a OntologyDefinition,
    names: BTreeMap<&'a str, ElementRef>,
    labels: BTreeMap<u8, BTreeSet<u64>>,
    attrs: Vec<Attribute>,
}
impl Binder<'_> {
    fn predicate(&self, n: Name<'_>) -> Result<(u32, Datatype)> {
        let mut found = self
            .model
            .tbox
            .predicates
            .iter()
            .filter(|(_, p)| p.name == n.text);
        let Some((&id, p)) = found.next() else {
            return Err(LanguageError::binding(self.d, n.span, "unknown predicate"));
        };
        if found.next().is_some() {
            return Err(LanguageError::binding(
                self.d,
                n.span,
                "ambiguous predicate name",
            ));
        }
        Ok((id, p.datatype))
    }
    fn class(&self, n: Name<'_>) -> Result<u64> {
        let mut found = self
            .model
            .tbox
            .classes
            .iter()
            .filter(|(_, label)| label.as_str() == n.text);
        let Some((&id, _)) = found.next() else {
            return Err(LanguageError::binding(self.d, n.span, "unknown class"));
        };
        if found.next().is_some() {
            return Err(LanguageError::binding(
                self.d,
                n.span,
                "ambiguous class name",
            ));
        }
        Ok(id)
    }
    fn field(&mut self, f: Field<'_>) -> Result<(Source, Datatype)> {
        let owner = *self.names.get(f.name.text).ok_or_else(|| {
            LanguageError::binding(self.d, f.name.span, "unbound element variable")
        })?;
        let Some(n) = f.property else {
            return Ok((Source::Element(owner), Datatype::Node));
        };
        let (id, ty) = self.predicate(n)?;
        let ElementRef::Node(slot) = owner else {
            return Err(LanguageError::unsupported(
                self.d,
                n.span,
                "edge property projection",
            ));
        };
        let shaped = self.labels.get(&slot).is_some_and(|labels| {
            self.model.cbox.shapes.iter().any(|shape| {
                shape
                    .target_classes
                    .iter()
                    .any(|class| labels.contains(class))
                    && shape
                        .properties
                        .iter()
                        .any(|p| p.path == [PathStep::Forward(id)] && p.max_count == Some(1))
            })
        });
        if !self.model.rbox.functional.contains(&id) && !shaped {
            return Err(LanguageError::typed(
                self.d,
                n.span,
                "scalar property must be declared single-valued",
            ));
        }
        let predicate = PredId::new(id);
        let index = if let Some(index) = self
            .attrs
            .iter()
            .position(|p| p.owner == owner && p.predicate == predicate)
        {
            index
        } else {
            let index = self.attrs.len();
            self.attrs.push(Attribute {
                owner,
                predicate,
                ty,
            });
            index
        };
        Ok((Source::Property(index), ty))
    }
}
pub(super) fn compile<'a>(
    d: Dialect,
    s: &Statement<'a>,
    model: &'a OntologyDefinition,
    params: &BTreeMap<String, Value>,
) -> Result<Plan> {
    let mut binder = Binder {
        d,
        model,
        names: BTreeMap::new(),
        labels: BTreeMap::new(),
        attrs: Vec::new(),
    };
    let mut node_slots = Vec::new();
    let mut next = 0usize;
    let mut patterns = Vec::new();
    let mut witnessed = BTreeSet::new();
    for n in &s.nodes {
        let slot = if let Some(ElementRef::Node(id)) =
            n.name.and_then(|name| binder.names.get(name.text))
        {
            *id
        } else {
            let slot =
                u8::try_from(next).map_err(|_| LanguageError::budget(d, "variable slots"))?;
            next += 1;
            if let Some(name) = n.name {
                binder.names.insert(name.text, ElementRef::Node(slot));
            }
            slot
        };
        debug_assert_eq!(n.id, node_slots.len());
        node_slots.push(slot);
        if let Some(label) = n.label {
            let id = binder.class(label)?;
            if binder.labels.entry(slot).or_default().insert(id) {
                let node = NodeId::from_be_bytes(id.to_be_bytes())
                    .map_err(|_| LanguageError::internal(d))?;
                patterns.push(Pattern {
                    subject: Slot::Var(slot),
                    predicate: PredId::new(model.abox.type_predicate),
                    object: Slot::Const(EncodedValue::node(node)),
                });
            }
            witnessed.insert(slot);
        }
    }
    let mut repeated_edges = Vec::new();
    let mut repetition = None;
    for e in &s.edges {
        let (p, t) = binder.predicate(e.label)?;
        if t != Datatype::Node {
            return Err(LanguageError::typed(
                d,
                e.label.span,
                "edge type must have node range",
            ));
        }
        let index = patterns.len();
        if let Some(name) = e.name {
            match binder.names.get(name.text) {
                Some(ElementRef::Node(_)) => {
                    return Err(LanguageError::binding(
                        d,
                        name.span,
                        "node and edge variables share a name",
                    ));
                }
                Some(ElementRef::Edge(i)) => repeated_edges.push((*i, index)),
                None => {
                    binder.names.insert(name.text, ElementRef::Edge(index));
                }
            }
        }
        let (from, to) = (node_slots[e.from], node_slots[e.to]);
        if let Some((min, max, span)) = e.bounds {
            if s.edges.len() != 1 || s.nodes.len() != 2 || e.name.is_some() {
                return Err(LanguageError::unsupported(
                    d,
                    span,
                    "bounded reachability supports one anonymous directed edge",
                ));
            }
            repetition = Some((index, [from, to], min, max, span));
        }
        witnessed.extend([from, to]);
        patterns.push(Pattern {
            subject: Slot::Var(from),
            predicate: PredId::new(p),
            object: Slot::Var(to),
        });
    }
    let mut used = BTreeSet::new();
    let mut required = BTreeSet::new();
    let mut checks = Vec::new();
    let mut pinned = BTreeMap::new();
    for &(a, b) in &s.conditions {
        let check = match (a, b) {
            (Operand::Param(n), Operand::Param(_)) => {
                return Err(LanguageError::typed(
                    d,
                    n.span,
                    "comparison needs a typed graph operand",
                ));
            }
            (Operand::Field(f), Operand::Param(n)) | (Operand::Param(n), Operand::Field(f)) => {
                let (source, ty) = binder.field(f)?;
                let v = params
                    .get(n.text)
                    .ok_or_else(|| LanguageError::binding(d, n.span, "missing parameter"))?;
                used.insert(n.text);
                let cell = parameter(d, n.span, ty, v)?;
                if let (Source::Element(ElementRef::Node(slot)), Cell::Node(raw)) = (source, &cell)
                {
                    pinned.entry(slot).or_insert(*raw);
                }
                Check::Value(source, cell)
            }
            (Operand::Field(a), Operand::Field(b)) => {
                let (left, t) = binder.field(a)?;
                let (right, u) = binder.field(b)?;
                if t != u
                    && !matches!(
                        (t, u),
                        (Datatype::Decimal128 { .. }, Datatype::Decimal128 { .. })
                    )
                {
                    return Err(LanguageError::typed(
                        d,
                        b.name.span,
                        "incompatible comparison types",
                    ));
                }
                Check::Fields(left, right)
            }
        };
        match check {
            Check::Value(Source::Property(i), _) => {
                required.insert(i);
            }
            Check::Fields(a, b) => {
                for source in [a, b] {
                    if let Source::Property(i) = source {
                        required.insert(i);
                    }
                }
            }
            _ => {}
        }
        checks.push(check);
    }
    if used.len() != params.len() {
        return Err(LanguageError::binding(
            d,
            Span::new(0, 0),
            "unexpected parameter",
        ));
    }
    // An unlabelled component may acquire its first positive witness from WHERE.
    for i in required {
        let a = &binder.attrs[i];
        let ElementRef::Node(slot) = a.owner else {
            continue;
        };
        if witnessed.insert(slot) {
            let value =
                u8::try_from(next).map_err(|_| LanguageError::budget(d, "variable slots"))?;
            next += 1;
            patterns.push(Pattern {
                subject: Slot::Var(slot),
                predicate: a.predicate,
                object: Slot::Var(value),
            });
        }
    }
    if node_slots.iter().any(|n| !witnessed.contains(n)) {
        return Err(LanguageError::unsupported(
            d,
            Span::new(0, 0),
            "node enumeration without a positive witness",
        ));
    }
    let columns = s
        .fields
        .iter()
        .map(|&(field, alias)| Ok((alias.text.to_owned(), binder.field(field)?.0)))
        .collect::<Result<Vec<_>>>()?;
    if patterns.len() + binder.attrs.len() > MAX_ATOMS {
        return Err(LanguageError::budget(d, "graph atoms"));
    }
    let order = s
        .order
        .iter()
        .map(|(name, desc)| {
            let i = columns
                .iter()
                .position(|(alias, _)| alias == name.text)
                .ok_or_else(|| {
                    LanguageError::binding(d, name.span, "ORDER BY requires a projected alias")
                })?;
            Ok((i, *desc))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut values = Vec::new();
    let reach = repetition
        .map(|(index, endpoints, min, max, span)| {
            let anchor = endpoints
                .iter()
                .copied()
                .find(|n| pinned.contains_key(n))
                .ok_or_else(|| {
                    LanguageError::unsupported(
                        d,
                        span,
                        "bounded reachability requires a bound endpoint",
                    )
                })?;
            let declared = if min == 0 {
                model
                    .tbox
                    .predicates
                    .keys()
                    .copied()
                    .chain([model.abox.type_predicate])
                    .map(PredId::new)
                    .collect()
            } else {
                BTreeSet::new()
            };
            Ok(Reach {
                index,
                endpoints,
                anchor,
                min,
                max,
                declared,
            })
        })
        .transpose()?;
    let mut substitutions = BTreeMap::new();
    for (&slot, raw) in &pinned {
        let index =
            u8::try_from(values.len()).map_err(|_| LanguageError::budget(d, "parameter slots"))?;
        let node =
            NodeId::from_be_bytes(raw.to_be_bytes()).map_err(|_| LanguageError::internal(d))?;
        values.push(EncodedValue::node(node));
        substitutions.insert(slot, index);
    }
    for p in &mut patterns {
        for slot in [&mut p.subject, &mut p.object] {
            if let Slot::Var(v) = *slot
                && let Some(&id) = substitutions.get(&v)
            {
                *slot = Slot::Param(id);
            }
        }
    }
    Ok(Plan {
        reach,
        patterns,
        params: values,
        constants: pinned,
        repeated_edges,
        attributes: binder.attrs,
        checks,
        columns,
        order,
        limit: s.limit,
    })
}
