use super::{Budget, Engine, EngineError, Source, Token, Work, slice::Slice};
use crate::program::Triple;
use ontobase_traits::{FactHandle, FactId, TimestampNs, TrustTier};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Premise {
    Stated(FactId),
    Inferred(Triple),
}

#[derive(Clone, Debug)]
pub struct Proof {
    pub leaves: Vec<FactHandle>,
    pub trust: TrustTier,
    pub rules: Vec<String>,
    pub derivations: Vec<(Triple, String, Vec<Premise>)>,
}

impl Engine {
    pub(super) fn slice_at(&self, t: TimestampNs) -> Option<&Slice> {
        self.slices
            .range(..=t.0)
            .next_back()
            .map(|(_, s)| s.effective())
    }

    /// Gather candidate leaf handles for an internal call to the security
    /// plugin. Their union is not itself a sufficient proof of authorization.
    pub fn leaf_handles(
        &self,
        key: Triple,
        at: TimestampNs,
        budget: &Budget,
    ) -> Result<Vec<FactHandle>, EngineError> {
        Ok(self
            .candidate_leaves(key, at, &mut Work::new(budget))?
            .into_iter()
            .map(|(_, h)| h)
            .collect())
    }

    pub(crate) fn candidate_leaves(
        &self,
        key: Triple,
        at: TimestampNs,
        work: &mut Work<'_>,
    ) -> Result<Vec<(Source, FactHandle)>, EngineError> {
        let Some(slice) = self.slice_at(at) else {
            return Ok(vec![]);
        };
        let mut todo = vec![key];
        let mut visited = BTreeSet::new();
        let mut leaves = BTreeSet::new();
        while let Some(head) = todo.pop() {
            work.visit(1)?;
            if !visited.insert(head) {
                continue;
            }
            work.allocate(96)?;
            for w in slice
                .supports
                .get(&head)
                .into_iter()
                .flat_map(|set| set.iter())
            {
                work.rule = Some(w.rule);
                for &t in &w.premises {
                    work.visit(1)?;
                    work.allocate(96)?;
                    match t {
                        Token::Source(s) => {
                            leaves.insert(s);
                        }
                        Token::Derived(k) => todo.push(k),
                    }
                }
            }
        }
        leaves
            .into_iter()
            .map(|s| Ok((s, self.leaf(s)?.clone())))
            .collect()
    }
    fn leaf(&self, source: Source) -> Result<&FactHandle, EngineError> {
        self.stated
            .get(&source)
            .map(|r| &r.handle)
            .ok_or(EngineError::Invalid("dangling Stated support"))
    }

    /// Compute a least fixed point of authorized ground witnesses within the
    /// requested conclusion's backward slice. Each chosen witness refers only
    /// to already-confirmed premises. A cyclic witness cannot seed a proof.
    pub fn authorize(
        &self,
        key: Triple,
        at: TimestampNs,
        allowed: impl Fn(&FactHandle) -> bool,
        budget: &Budget,
    ) -> Result<Option<Proof>, EngineError> {
        self.authorize_slots(key, at, |_, h| allowed(h), budget)
    }
    pub(crate) fn authorize_slots(
        &self,
        key: Triple,
        at: TimestampNs,
        allowed: impl Fn(Source, &FactHandle) -> bool,
        budget: &Budget,
    ) -> Result<Option<Proof>, EngineError> {
        let mut work = Work::new(budget);
        self.authorize_with_work(key, at, allowed, &mut work)
    }

    pub(crate) fn authorize_with_work(
        &self,
        key: Triple,
        at: TimestampNs,
        allowed: impl Fn(Source, &FactHandle) -> bool,
        work: &mut Work<'_>,
    ) -> Result<Option<Proof>, EngineError> {
        let Some(slice) = self.slice_at(at) else {
            return Ok(None);
        };
        let mut active = BTreeSet::new();
        let mut pending = vec![key];
        while let Some(head) = pending.pop() {
            if !active.insert(head) {
                continue;
            }
            work.allocate(96)?;
            for w in slice
                .supports
                .get(&head)
                .into_iter()
                .flat_map(|set| set.iter())
            {
                for t in &w.premises {
                    work.visit(1)?;
                    if let Token::Derived(k) = t {
                        work.allocate(64)?;
                        pending.push(*k);
                    }
                }
            }
        }
        let mut known = BTreeMap::new();
        let mut depth = 0;
        while !known.contains_key(&key) {
            let mut found = Vec::new();
            for head in &active {
                for w in slice
                    .supports
                    .get(head)
                    .into_iter()
                    .flat_map(|set| set.iter())
                {
                    work.rule = Some(w.rule);
                    let mut grounded = true;
                    for t in &w.premises {
                        work.visit(1)?;
                        grounded &= match t {
                            Token::Source(s) => allowed(*s, self.leaf(*s)?),
                            Token::Derived(k) => known.contains_key(k),
                        };
                        if !grounded {
                            break;
                        }
                    }
                    if grounded {
                        work.allocate(128)?;
                        found.push((*head, w.clone()));
                        break;
                    }
                }
            }
            if found.is_empty() {
                return Ok(None);
            }
            depth += 1;
            work.depth(depth)?;
            for (head, witness) in found {
                active.remove(&head);
                known.insert(head, witness);
            }
        }
        let mut visited = BTreeSet::new();
        let mut leaves = BTreeSet::new();
        let mut rules = BTreeSet::new();
        let mut derivations = Vec::new();
        pending.push(key);
        while let Some(head) = pending.pop() {
            if !visited.insert(head) {
                continue;
            }
            let w = known
                .get(&head)
                .ok_or(EngineError::Invalid("missing confirmed witness"))?;
            let rule = self
                .rule_names
                .get(w.rule)
                .ok_or(EngineError::Invalid("unknown witness rule"))?;
            let mut premises = Vec::with_capacity(w.premises.len());
            work.allocate(
                128 + rule.len().saturating_mul(2) + w.premises.len().saturating_mul(128),
            )?;
            for t in &w.premises {
                work.visit(1)?;
                premises.push(match t {
                    Token::Source(s) => {
                        leaves.insert(*s);
                        Premise::Stated(self.leaf(*s)?.id)
                    }
                    Token::Derived(k) => {
                        pending.push(*k);
                        Premise::Inferred(*k)
                    }
                });
            }
            rules.insert(rule.clone());
            derivations.push((head, rule.clone(), premises));
        }
        let leaves = leaves
            .into_iter()
            .map(|s| self.leaf(s).cloned())
            .collect::<Result<Vec<_>, _>>()?;
        let trust = leaves
            .iter()
            .fold(TrustTier::SystemVerified, |tier, f| tier.combine(f.trust));
        Ok(Some(Proof {
            leaves,
            trust,
            rules: rules.into_iter().collect(),
            derivations,
        }))
    }
}
