use super::{EngineError, Token, Work, arrangement::Map};
use crate::program::{Atom, Rule, Term, Triple};
use ontobase_traits::{EncodedValue, NodeId, PredId};
use std::collections::BTreeSet;
mod identity_join;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Entry {
    triple: Triple,
    token: Token,
}

/// Arrangements of logical L1 keys. Each entry still identifies the original
/// physical input used by the proof; zero L1 facts are published.
#[derive(Clone, Default)]
pub(super) struct Index {
    subjects: Map<PredId, Map<EncodedValue, Map<Entry, ()>>>,
    objects: Map<PredId, Map<EncodedValue, Map<Entry, ()>>>,
    // Only Stated identity edges are axioms. Inferred projections cannot
    // become independent roots after a bridge is withdrawn.
    identities: Map<NodeId, Map<(NodeId, Token), ()>>,
}

impl Index {
    pub fn update(&mut self, triple: Triple, token: Token, insert: bool) {
        let entry = Entry { triple, token };
        for (index, key) in [
            (&mut self.subjects, EncodedValue::node(triple.subject)),
            (&mut self.objects, triple.object),
        ] {
            if insert {
                index.update_default(triple.predicate, |groups| {
                    groups.update_default(key, |set| set.insert(entry, ()))
                });
            } else if let Some(groups) = index.get_mut(&triple.predicate) {
                if let Some(group) = groups.get_mut(&key) {
                    group.remove(&entry);
                    if group.is_empty() {
                        groups.remove(&key);
                    }
                }
                if groups.is_empty() {
                    index.remove(&triple.predicate);
                }
            }
        }
    }

    fn visit(
        &self,
        predicate: PredId,
        subject: Option<EncodedValue>,
        object: Option<EncodedValue>,
        mut visit: impl FnMut(Entry) -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        let (index, key) = if subject.is_some() || object.is_none() {
            (&self.subjects, subject)
        } else {
            (&self.objects, object)
        };
        if let Some(groups) = index.get(&predicate) {
            if let Some(key) = key {
                if let Some(group) = groups.get(&key) {
                    for (&entry, ()) in group.iter() {
                        visit(entry)?;
                    }
                }
            } else {
                for (_, group) in groups.iter() {
                    for (&entry, ()) in group.iter() {
                        visit(entry)?;
                    }
                }
            }
        }
        Ok(())
    }
}

fn value(term: &Term, bindings: &[(u8, EncodedValue)]) -> Option<EncodedValue> {
    match term {
        Term::Const(c) => Some(*c),
        Term::Var(i) => bindings.iter().find(|(var, _)| var == i).map(|(_, v)| *v),
    }
}
fn bind(term: &Term, candidate: EncodedValue, bindings: &mut Vec<(u8, EncodedValue)>) -> bool {
    match value(term, bindings) {
        Some(bound) => bound == candidate,
        None => {
            if let Term::Var(i) = term {
                bindings.push((*i, candidate));
            }
            true
        }
    }
}
fn unify(atom: &Atom, triple: Triple, bindings: &mut Vec<(u8, EncodedValue)>) -> bool {
    atom.predicate == triple.predicate
        && bind(&atom.subject, EncodedValue::node(triple.subject), bindings)
        && bind(&atom.object, triple.object, bindings)
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Witness {
    pub rule: usize,
    pub head: Triple,
    pub premises: Vec<Token>,
}

pub(super) struct Join<'a> {
    pub index: &'a Index,
    pub rule: &'a Rule,
    pub rule_index: usize,
    pub output: &'a mut BTreeSet<Witness>,
    pub identity_head: bool,
}
impl Join<'_> {
    pub fn anchor(
        &mut self,
        pos: usize,
        triple: Triple,
        token: Token,
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        if !self.identity_head && self.rule.matches_identity() && !self.index.identities.is_empty()
        {
            return self.identity_anchor(pos, Entry { triple, token }, work);
        }
        let mut bindings = Vec::new();
        if !unify(&self.rule.body[pos], triple, &mut bindings) {
            return Ok(());
        }
        let mut premises = vec![None; self.rule.body.len()];
        premises[pos] = Some(token);
        self.extend(&mut bindings, &mut premises, work)
    }
    fn extend(
        &mut self,
        bindings: &mut Vec<(u8, EncodedValue)>,
        premises: &mut [Option<Token>],
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        // Prefer a bound lookup after anchoring any of the changed inputs.
        let next = self
            .rule
            .body
            .iter()
            .enumerate()
            .filter(|(i, _)| premises[*i].is_none())
            .max_by_key(|(_, a)| {
                u8::from(value(&a.subject, bindings).is_some())
                    + u8::from(value(&a.object, bindings).is_some())
            });
        if let Some((i, atom)) = next {
            let before = bindings.len();
            let subject = value(&atom.subject, bindings);
            let object = value(&atom.object, bindings);
            self.index.visit(atom.predicate, subject, object, |entry| {
                work.visit(1)?;
                if unify(atom, entry.triple, bindings) {
                    premises[i] = Some(entry.token);
                    self.extend(bindings, premises, work)?;
                    premises[i] = None;
                }
                bindings.truncate(before);
                Ok(())
            })?;
        } else {
            let s = value(&self.rule.head.subject, bindings)
                .ok_or(EngineError::Invalid("unbound head subject"))?;
            let Ok(bytes) = s.as_bytes().try_into() else {
                return Ok(());
            };
            let Ok(subject) = NodeId::from_be_bytes(bytes) else {
                return Ok(());
            };
            let object = value(&self.rule.head.object, bindings)
                .ok_or(EngineError::Invalid("unbound head object"))?;
            let head = Triple {
                subject,
                predicate: self.rule.head.predicate,
                object,
            };
            let witness = Witness {
                rule: self.rule_index,
                head,
                premises: premises.iter().flatten().copied().collect(),
            };
            if self.output.insert(witness) {
                work.allocate(size_of::<Witness>() + premises.len() * size_of::<Token>())?;
            }
        }
        Ok(())
    }
}
