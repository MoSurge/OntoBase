//! Equality-aware joins retain the exact Stated bridges as witness premises.
//! Logical bindings use body order, regardless of which input triggered a delta.
use super::*;
use crate::program::object_node;
use std::collections::VecDeque;

impl Index {
    pub(in crate::engine) fn update_identity(
        &mut self,
        token: Token,
        insert: bool,
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        let edge = token.triple();
        let target = object_node(edge.object)
            .ok_or(EngineError::Invalid("sameAs requires a node target"))?;
        for (a, b) in [(edge.subject, target), (target, edge.subject)] {
            work.visit(1)?;
            if insert {
                work.allocate(128)?;
                self.identities
                    .update_default(a, |links| links.insert((b, token), ()));
            } else if let Some(links) = self.identities.get_mut(&a) {
                links.remove(&(b, token));
                if links.is_empty() {
                    self.identities.remove(&a);
                }
            }
        }
        Ok(())
    }

    fn members(
        &self,
        origin: NodeId,
        work: &mut Work<'_>,
    ) -> Result<BTreeSet<NodeId>, EngineError> {
        let mut members = BTreeSet::from([origin]);
        let mut queue = VecDeque::from([(origin, 0)]);
        while let Some((node, depth)) = queue.pop_front() {
            for (&(neighbor, _), ()) in self
                .identities
                .get(&node)
                .into_iter()
                .flat_map(|links| links.iter())
            {
                work.visit(1)?;
                if members.insert(neighbor) {
                    work.depth(depth + 1)?;
                    work.allocate(64)?;
                    queue.push_back((neighbor, depth + 1));
                }
            }
        }
        Ok(members)
    }

    pub(in crate::engine) fn identity_anchors(
        &self,
        origin: NodeId,
        visited: &mut BTreeSet<NodeId>,
        anchors: &mut BTreeSet<Token>,
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        if visited.contains(&origin) {
            return Ok(());
        }
        for member in self.members(origin, work)? {
            visited.insert(member);
            let key = EncodedValue::node(member);
            for index in [&self.subjects, &self.objects] {
                for (_, groups) in index.iter() {
                    work.visit(1)?;
                    if let Some(entries) = groups.get(&key) {
                        for (entry, ()) in entries.iter() {
                            work.visit(1)?;
                            if anchors.insert(entry.token) {
                                work.allocate(80)?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Do not absorb an alternative path. A different set of edges may be
    /// the only proof allowed to a caller, or may survive a subsequent delete.
    fn paths(
        &self,
        from: EncodedValue,
        to: EncodedValue,
        work: &mut Work<'_>,
    ) -> Result<Vec<Vec<Token>>, EngineError> {
        if from == to {
            return Ok(vec![Vec::new()]);
        }
        let (Some(start), Some(goal)) = (object_node(from), object_node(to)) else {
            return Ok(Vec::new());
        };
        let mut paths = Vec::new();
        let mut queue = vec![(start, vec![start], Vec::new())];
        while let Some((member, visited, prefix)) = queue.pop() {
            for (&(next, edge), ()) in self
                .identities
                .get(&member)
                .into_iter()
                .flat_map(|links| links.iter())
            {
                work.visit(1)?;
                if visited.contains(&next) {
                    continue;
                }
                work.depth(prefix.len() + 1)?;
                work.allocate(
                    64 + (visited.len() + 1) * size_of::<NodeId>()
                        + (prefix.len() + 1) * size_of::<Token>(),
                )?;
                let mut proof = prefix.clone();
                proof.push(edge);
                if next == goal {
                    paths.push(proof);
                } else {
                    let mut nodes = visited.clone();
                    nodes.push(next);
                    queue.push((next, nodes, proof));
                }
            }
        }
        Ok(paths)
    }
}

#[derive(Default)]
struct Derivation {
    bindings: Vec<(u8, EncodedValue)>,
    premises: Vec<Token>,
    bridges: Vec<Token>,
}

impl Join<'_> {
    pub(super) fn identity_anchor(
        &mut self,
        pos: usize,
        entry: Entry,
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        self.join_next(pos, entry, &mut Derivation::default(), work)
    }

    fn join_next(
        &mut self,
        pos: usize,
        anchor: Entry,
        state: &mut Derivation,
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        let i = state.premises.len();
        let Some(&atom) = self.rule.body.get(i) else {
            let Some(subject) =
                value(&self.rule.head.subject, &state.bindings).and_then(object_node)
            else {
                return Ok(());
            };
            let object = value(&self.rule.head.object, &state.bindings)
                .ok_or(EngineError::Invalid("unbound head object"))?;
            let head = Triple {
                subject,
                predicate: self.rule.head.predicate,
                object,
            };
            let mut premises = state.premises.clone();
            premises.extend_from_slice(&state.bridges);
            work.allocate(96 + premises.len() * size_of::<Token>())?;
            self.output.insert(Witness {
                rule: self.rule_index,
                head,
                premises,
            });
            return Ok(());
        };
        let entries = if i == pos {
            vec![anchor]
        } else {
            // Prefer a binding from the current prefix. If the changed body
            // position is later, its shared variables can also seed the lookup.
            let anchor_atom = self.rule.body[pos];
            let lookup = |term| {
                value(&term, &state.bindings).or_else(|| {
                    if term == anchor_atom.subject {
                        Some(EncodedValue::node(anchor.triple.subject))
                    } else if term == anchor_atom.object {
                        Some(anchor.triple.object)
                    } else {
                        None
                    }
                })
            };
            let subject = lookup(atom.subject);
            let key = subject.or_else(|| lookup(atom.object));
            let keys = match key.and_then(object_node) {
                Some(node) => self
                    .index
                    .members(node, work)?
                    .into_iter()
                    .map(|n| Some(EncodedValue::node(n)))
                    .collect(),
                None => vec![key],
            };
            let mut entries = Vec::new();
            for key in keys {
                let (s, o) = if subject.is_some() {
                    (key, None)
                } else {
                    (None, key)
                };
                self.index.visit(atom.predicate, s, o, |entry| {
                    work.visit(1)?;
                    work.allocate(size_of::<Entry>())?;
                    entries.push(entry);
                    Ok(())
                })?;
            }
            entries
        };
        for entry in entries {
            work.visit(1)?;
            let before = state.bindings.len();
            let mut options = [Vec::new(), Vec::new()];
            for ((term, actual), paths) in [
                (atom.subject, EncodedValue::node(entry.triple.subject)),
                (atom.object, entry.triple.object),
            ]
            .into_iter()
            .zip(&mut options)
            {
                if let Some(required) = value(&term, &state.bindings) {
                    *paths = self.index.paths(required, actual, work)?;
                } else if let Term::Var(id) = term {
                    state.bindings.push((id, actual));
                    paths.push(Vec::new());
                }
            }
            let bridges = state.bridges.len();
            state.premises.push(entry.token);
            for subject in &options[0] {
                for object in &options[1] {
                    work.visit(1)?;
                    state.bridges.extend_from_slice(subject);
                    state.bridges.extend_from_slice(object);
                    self.join_next(pos, anchor, state, work)?;
                    state.bridges.truncate(bridges);
                }
            }
            state.premises.pop();
            state.bindings.truncate(before);
        }
        Ok(())
    }
}
