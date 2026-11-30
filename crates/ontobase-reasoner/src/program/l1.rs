use super::{Fuel, ProgramError, Triple, object_node};
use ontobase_metamodel::CompiledOntology;
use ontobase_traits::{ConceptId, EncodedValue, NodeId, PredId, RoaringBitmap};
use std::collections::{BTreeMap, BTreeSet};

/// Per physical predicate, row-local projections and the classes implied at
/// each endpoint. Orientation is relative to the original assertion.
#[derive(Default)]
struct Projections {
    forward: RoaringBitmap,
    inverse: RoaringBitmap,
    domains: RoaringBitmap,
    ranges: RoaringBitmap,
}

pub(super) struct Rewrites {
    type_id: PredId,
    classes: Vec<ConceptId>,
    ancestors: Vec<RoaringBitmap>,
    children: Vec<RoaringBitmap>,
    projections: BTreeMap<u32, Projections>,
    sources: BTreeMap<u32, RoaringBitmap>,
    type_has_role_axioms: bool,
}

impl Rewrites {
    /// Backwards apply one row-local L1 projection to a bound magic predicate.
    /// Each preimage is a physical atom with its own argument orientation. A
    /// generated rdf:type can itself have role axioms; close those demands too.
    pub(super) fn preimages(
        &self,
        goal: crate::sandbox::Demand,
        mut visit: impl FnMut() -> ontobase_traits::Result<()>,
    ) -> ontobase_traits::Result<BTreeSet<crate::sandbox::Demand>> {
        use crate::sandbox::Demand;
        let mut seen = BTreeSet::new();
        let mut todo = vec![goal];
        let mut out = BTreeSet::new();
        while let Some(query) = todo.pop() {
            visit()?;
            if !seen.insert(query) {
                continue;
            }
            let mut objects = BTreeSet::from([query.object]);
            if query.predicate == self.type_id
                && let Some(NodeId::Concept(c)) = query.object.and_then(object_node)
                && let Some(descendants) = self.descendants(c)
            {
                for i in descendants {
                    visit()?;
                    if let Some(c) = self.class(i) {
                        objects.insert(Some(EncodedValue::node(NodeId::Concept(c))));
                    }
                }
            }
            for raw in self.sources(query.predicate) {
                let p = PredId::new(raw);
                let mut add = |s: Option<EncodedValue>,
                               o: Option<EncodedValue>|
                 -> ontobase_traits::Result<()> {
                    visit()?;
                    if s.is_some_and(|s| object_node(s).is_none()) {
                        return Ok(());
                    }
                    let physical = Demand {
                        predicate: p,
                        subject: s,
                        object: o,
                    };
                    if out.insert(physical) && p == self.type_id && self.type_has_role_axioms {
                        todo.push(physical);
                    }
                    Ok(())
                };
                let Some(map) = self.projections.get(&raw) else {
                    add(query.subject, query.object)?;
                    continue;
                };
                for &o in &objects {
                    if map.forward.contains(query.predicate.get()) {
                        add(query.subject, o)?;
                    }
                    if map.inverse.contains(query.predicate.get()) {
                        add(o, query.subject)?;
                    }
                }
                if query.predicate == self.type_id {
                    let matches = |classes: &RoaringBitmap| {
                        query.object.map_or_else(
                        || !classes.is_empty(),
                        |value| matches!(object_node(value), Some(NodeId::Concept(c)) if self.ordinal(c).is_some_and(|i| classes.contains(i))),
                    )
                    };
                    if matches(&map.domains) {
                        add(query.subject, None)?;
                    }
                    if matches(&map.ranges) {
                        add(None, query.subject)?;
                    }
                }
            }
        }
        Ok(out)
    }
    pub(super) fn build(
        model: &CompiledOntology,
        max_nodes: usize,
        fuel: &mut Fuel,
    ) -> Result<Self, ProgramError> {
        let def = model.definition();
        let type_id = def.abox.type_predicate;
        let t = &def.tbox;
        let r = &def.rbox;
        if t.classes.len() > u32::MAX as usize
            || t.classes.len().saturating_add(t.predicates.len()) > max_nodes
        {
            return Err(ProgramError::Budget("L1 schema nodes"));
        }
        // Raw class words may use all 64 bits. Only these schema-local ranks
        // inhabit the 32-bit Roaring bitmaps.
        let classes = t
            .classes
            .keys()
            .map(|x| {
                ConceptId::from_be_bytes(x.to_be_bytes())
                    .map_err(|e| ProgramError::Invalid(e.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let ordinal = |raw: u64| -> Result<u32, ProgramError> {
            let id = ConceptId::from_be_bytes(raw.to_be_bytes())
                .map_err(|e| ProgramError::Invalid(e.to_string()))?;
            classes
                .binary_search(&id)
                .map(|n| n as u32)
                .map_err(|_| ProgramError::Invalid("unknown class".into()))
        };
        let mut parents = vec![Vec::new(); classes.len()];
        for (a, b) in t.subclass.iter().copied().chain(
            t.equivalent_classes
                .iter()
                .flat_map(|&(a, b)| [(a, b), (b, a)]),
        ) {
            fuel.charge(1)?;
            parents[ordinal(a)? as usize].push(ordinal(b)?);
        }
        let mut children = vec![RoaringBitmap::new(); classes.len()];
        let mut ancestors = Vec::with_capacity(classes.len());
        for (source, class) in classes.iter().enumerate() {
            let mut seen = RoaringBitmap::new();
            let mut todo = vec![source as u32];
            while let Some(current) = todo.pop() {
                fuel.charge(1)?;
                if seen.insert(current) {
                    children[current as usize].insert(source as u32);
                    todo.extend_from_slice(&parents[current as usize]);
                }
            }
            // Hierarchy is the authoritative equivalence/Tree-Cover + 2-Hop
            // index. Only explore declared arcs, avoiding an all-pairs scan.
            for ancestor in &seen {
                fuel.charge(1)?;
                if !model.classes().is_subtype(
                    u64::from_be_bytes(class.to_be_bytes()),
                    u64::from_be_bytes(classes[ancestor as usize].to_be_bytes()),
                ) {
                    return Err(ProgramError::Invalid("inconsistent class hierarchy".into()));
                }
            }
            ancestors.push(seen);
        }
        let mut arcs: BTreeMap<u32, Vec<(u32, bool)>> = BTreeMap::new();
        for (a, b) in r.subproperty.iter().copied().chain(
            r.equivalent_properties
                .iter()
                .flat_map(|&(a, b)| [(a, b), (b, a)]),
        ) {
            fuel.charge(1)?;
            if !model.properties().is_subtype(a, b) {
                return Err(ProgramError::Invalid(
                    "inconsistent property hierarchy".into(),
                ));
            }
            arcs.entry(a).or_default().push((b, false));
        }
        for &(a, b) in &r.inverses {
            fuel.charge(2)?;
            arcs.entry(a).or_default().push((b, true));
            arcs.entry(b).or_default().push((a, true));
        }
        let mut projections = BTreeMap::new();
        let mut sources: BTreeMap<u32, RoaringBitmap> = BTreeMap::new();
        let mut produces_types = RoaringBitmap::new();
        for &source in t.predicates.keys().chain(std::iter::once(&type_id)) {
            if projections.contains_key(&source) {
                continue;
            }
            let mut map = Projections::default();
            let mut todo = vec![(source, false)];
            while let Some((p, reversed)) = todo.pop() {
                fuel.charge(1)?;
                let direction = if reversed {
                    &mut map.inverse
                } else {
                    &mut map.forward
                };
                if !direction.insert(p) {
                    continue;
                }
                sources.entry(p).or_default().insert(source);
                if let Some(property) = t.predicates.get(&p) {
                    let (subject_classes, object_classes) = if reversed {
                        (&mut map.ranges, &mut map.domains)
                    } else {
                        (&mut map.domains, &mut map.ranges)
                    };
                    for (class, dst) in [
                        (property.domain, subject_classes),
                        (property.range, object_classes),
                    ] {
                        if let Some(class) = class {
                            let implied = &ancestors[ordinal(class)? as usize];
                            fuel.charge(implied.len() as usize)?;
                            *dst |= implied;
                        }
                    }
                }
                if let Some(edges) = arcs.get(&p) {
                    todo.extend(edges.iter().map(|&(q, flip)| (q, reversed ^ flip)));
                }
            }
            if map.forward.contains(type_id)
                || map.inverse.contains(type_id)
                || !map.domains.is_empty()
                || !map.ranges.is_empty()
            {
                produces_types.insert(source);
            }
            projections.insert(source, map);
        }
        let type_map = &projections[&type_id];
        let type_has_role_axioms = type_map.forward.len() > 1
            || !type_map.inverse.is_empty()
            || !type_map.ranges.is_empty()
            || !type_map.domains.is_empty();
        if type_has_role_axioms {
            // rdf:type itself can have role axioms in a custom model. A
            // one-row rewrite can then revisit type assertions over only the
            // two original terms plus declared classes. Bound that worst case
            // at registration so runtime evaluation stays finite and exact.
            let terms = classes.len().saturating_add(2);
            let fanout = type_map.forward.len()
                + type_map.inverse.len()
                + type_map.domains.len()
                + type_map.ranges.len()
                + 2 * terms as u64;
            fuel.charge(terms.saturating_mul(terms).saturating_mul(fanout as usize))?;
        }
        for p in type_map.forward.iter().chain(&type_map.inverse) {
            fuel.charge(produces_types.len() as usize)?;
            *sources.entry(p).or_default() |= &produces_types;
        }
        Ok(Self {
            type_id: PredId::new(type_id),
            classes,
            ancestors,
            children,
            projections,
            sources,
            type_has_role_axioms,
        })
    }

    pub(super) fn ordinal(&self, id: ConceptId) -> Option<u32> {
        self.classes.binary_search(&id).ok().map(|i| i as u32)
    }
    pub(super) fn class(&self, i: u32) -> Option<ConceptId> {
        self.classes.get(i as usize).copied()
    }
    pub(super) fn descendants(&self, id: ConceptId) -> Option<&RoaringBitmap> {
        self.children.get(self.ordinal(id)? as usize)
    }
    pub(super) fn sources(&self, p: PredId) -> RoaringBitmap {
        self.registered_sources(p)
            .cloned()
            .unwrap_or_else(|| RoaringBitmap::from_iter([p.get()]))
    }
    pub(super) fn registered_sources(&self, p: PredId) -> Option<&RoaringBitmap> {
        self.sources.get(&p.get())
    }

    /// A bound class query over a plain membership assertion needs only one
    /// bitmap probe. Role axioms on the type predicate can also change the
    /// subject, and therefore require the general projection.
    pub(super) fn type_match(
        &self,
        physical: Triple,
        predicate: PredId,
        object: EncodedValue,
    ) -> Option<bool> {
        if self.type_has_role_axioms
            || physical.predicate != self.type_id
            || predicate != self.type_id
        {
            return None;
        }
        if physical.object == object {
            return Some(true);
        }
        let Some(NodeId::Concept(wanted)) = object_node(object) else {
            return Some(false);
        };
        let Some(NodeId::Concept(actual)) = object_node(physical.object) else {
            return Some(false);
        };
        Some(
            self.ordinal(actual)
                .zip(self.descendants(wanted))
                .is_some_and(|(i, members)| members.contains(i)),
        )
    }

    pub(super) fn expand<E>(
        &self,
        source: Triple,
        mut visit: impl FnMut() -> Result<(), E>,
    ) -> Result<BTreeSet<Triple>, E> {
        visit()?;
        let mut output = BTreeSet::new();
        let mut todo = vec![source];
        output.insert(source);
        while let Some(fact) = todo.pop() {
            let Some(map) = self.projections.get(&fact.predicate.get()) else {
                continue;
            };
            let object = object_node(fact.object);
            let mut add = |new: Triple| -> Result<(), E> {
                visit()?;
                if output.insert(new) && new.predicate == self.type_id && self.type_has_role_axioms
                {
                    todo.push(new);
                }
                Ok(())
            };
            for q in &map.forward {
                let row = Triple {
                    predicate: PredId::new(q),
                    ..fact
                };
                add(row)?;
                if row.predicate == self.type_id {
                    self.add_superclasses(row, &mut add)?;
                }
            }
            let mut add_types = |s, ordinals: &RoaringBitmap| -> Result<(), E> {
                for i in ordinals {
                    add(Triple {
                        subject: s,
                        predicate: self.type_id,
                        object: EncodedValue::node(NodeId::Concept(self.classes[i as usize])),
                    })?;
                }
                Ok(())
            };
            add_types(fact.subject, &map.domains)?;
            if let Some(o) = object {
                add_types(o, &map.ranges)?;
                for q in &map.inverse {
                    let row = Triple {
                        subject: o,
                        predicate: PredId::new(q),
                        object: EncodedValue::node(fact.subject),
                    };
                    add(row)?;
                    if row.predicate == self.type_id {
                        self.add_superclasses(row, &mut add)?;
                    }
                }
            }
        }
        Ok(output)
    }

    fn add_superclasses<E>(
        &self,
        row: Triple,
        add: &mut impl FnMut(Triple) -> Result<(), E>,
    ) -> Result<(), E> {
        if let Some(NodeId::Concept(class)) = object_node(row.object)
            && let Some(i) = self.ordinal(class)
        {
            for ordinal in &self.ancestors[i as usize] {
                add(Triple {
                    object: EncodedValue::node(NodeId::Concept(self.classes[ordinal as usize])),
                    ..row
                })?;
            }
        }
        Ok(())
    }
}
