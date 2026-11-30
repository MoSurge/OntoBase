//! Factorized, retractable proof bags over the finite ground support graph.
use crate::{program::Triple, semiring::Scores};
use ontobase_traits::{FactRecord, PolicyTagSet, TimestampNs};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

use super::{
    Engine, EngineError, Source, Token, Work, arrangement::Map, index::Witness, slice::Slice,
};

/// One conjunct in a factorized policy polynomial. Inferred factors reference
/// the whole premise bag (including its alternatives) at this same time slice.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PolicyFactor {
    Leaf {
        namespace: Arc<str>,
        tags: Arc<PolicyTagSet>,
    },
    Inferred(Triple),
}

/// Internal, unfiltered histograms of direct rule instances. A nested premise
/// contributes its three coordinate extrema here; its alternatives remain
/// independently addressable in that premise's own bag. The ordered premises
/// and distinct rule/leaf identities remain in the witness directory. A
/// caller-facing score must be evaluated on fully authorized proofs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SupportCounts {
    pub scores: BTreeMap<Scores, u64>,
    pub policies: BTreeMap<Vec<PolicyFactor>, u64>,
}

#[derive(Clone, PartialEq, Eq)]
struct Contribution {
    scores: Scores,
    policy: Vec<PolicyFactor>,
}

#[derive(Clone, Default)]
struct Bag {
    witnesses: BTreeMap<Arc<Witness>, Contribution>,
    counts: SupportCounts,
}

fn increment<K: Ord>(counts: &mut BTreeMap<K, u64>, key: K) -> Result<(), EngineError> {
    let count = counts.entry(key).or_default();
    *count = count
        .checked_add(1)
        .ok_or(EngineError::Invalid("proof count overflow"))?;
    Ok(())
}

fn decrement<K: Ord>(counts: &mut BTreeMap<K, u64>, key: &K) -> Result<(), EngineError> {
    let count = counts
        .get_mut(key)
        .ok_or(EngineError::Invalid("missing proof contribution"))?;
    *count = count
        .checked_sub(1)
        .ok_or(EngineError::Invalid("proof count underflow"))?;
    if *count == 0 {
        counts.remove(key);
    }
    Ok(())
}

impl Bag {
    fn remove(&mut self, witness: &Witness) -> Result<(), EngineError> {
        if let Some(old) = self.witnesses.remove(witness) {
            decrement(&mut self.counts.scores, &old.scores)?;
            decrement(&mut self.counts.policies, &old.policy)?;
        }
        Ok(())
    }

    fn replace(&mut self, witness: &Arc<Witness>, next: Contribution) -> Result<(), EngineError> {
        if self.witnesses.get(witness) == Some(&next) {
            return Ok(());
        }
        self.remove(witness)?;
        increment(&mut self.counts.scores, next.scores.clone())?;
        increment(&mut self.counts.policies, next.policy.clone())?;
        self.witnesses.insert(witness.clone(), next);
        Ok(())
    }
}

#[derive(Clone, Default)]
pub(super) struct Annotations {
    bags: Map<Triple, Bag>,
    scores: Map<Triple, Scores>,
}

impl Annotations {
    pub(super) fn retract(
        &mut self,
        witness: &Witness,
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        work.visit(1)?;
        if let Some(bag) = self.bags.get_mut(&witness.head) {
            bag.remove(witness)?;
            if bag.witnesses.is_empty() {
                self.bags.remove(&witness.head);
            }
        }
        Ok(())
    }
}

impl Engine {
    /// Trusted materialization diagnostic. Public readers use authorized EXPLAIN.
    pub fn materialized_scores(&self, key: Triple, at: TimestampNs) -> Option<Scores> {
        self.slice_at(at)?.annotations.scores.get(&key).cloned()
    }

    /// Trusted raw multiplicities; names and scores may include private witnesses.
    pub fn support_counts(&self, key: Triple, at: TimestampNs) -> Option<&SupportCounts> {
        Some(&self.slice_at(at)?.annotations.bags.get(&key)?.counts)
    }
}

type Sources = BTreeMap<Source, Arc<FactRecord>>;

fn leaf(rows: &Sources, source: Source) -> Result<&FactRecord, EngineError> {
    rows.get(&source)
        .map(Arc::as_ref)
        .ok_or(EngineError::Invalid("missing grounded source"))
}

fn product(
    witness: &Witness,
    rows: &Sources,
    factors: &[Scores],
    strata: &[usize],
    values: &Map<Triple, Scores>,
    work: &mut Work<'_>,
) -> Result<Option<Scores>, EngineError> {
    work.rule = Some(witness.rule);
    work.stratum = strata.get(witness.rule).copied();
    work.visit(witness.premises.len())?;
    let mut result = factors
        .get(witness.rule)
        .cloned()
        .ok_or(EngineError::Invalid("missing compiled rule weight"))?;
    for premise in &witness.premises {
        let next = match *premise {
            Token::Source(source) => {
                result.product(&Scores::from_confidence(leaf(rows, source)?.confidence))
            }
            Token::Derived(key) => {
                let Some(value) = values.get(&key) else {
                    return Ok(None);
                };
                result.product(value)
            }
        };
        result = next.map_err(|mut error| {
            if let EngineError::Budget { rule, stratum, .. } = &mut error {
                *rule = work.rule;
                *stratum = work.stratum;
            }
            error
        })?;
    }
    Ok(Some(result))
}

fn monomial(witness: &Witness, rows: &Sources) -> Result<Vec<PolicyFactor>, EngineError> {
    let mut factors = Vec::with_capacity(witness.premises.len());
    for premise in &witness.premises {
        factors.push(match *premise {
            Token::Source(source) => {
                let handle = &leaf(rows, source)?.handle;
                PolicyFactor::Leaf {
                    namespace: handle.namespace.clone(),
                    tags: handle.policy_tags.clone(),
                }
            }
            Token::Derived(key) => PolicyFactor::Inferred(key),
        });
    }
    factors.sort_unstable();
    Ok(factors)
}

impl Slice {
    /// With a lowered or deleted root, reusing even *one* old interior score
    /// in a cycle would seed a spurious fixed point. Reset the complete
    /// downstream cone before admitting any surviving boundary valuations.
    pub(super) fn refresh_provenance(
        &mut self,
        rows: &Sources,
        factors: &[Scores],
        strata: &[usize],
        revisions: &[Token],
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        for source in revisions {
            for w in self
                .users
                .get(source)
                .into_iter()
                .flat_map(|set| set.iter())
            {
                work.visit(1)?;
                work.mark_support_change(w.head)?;
            }
        }
        let mut affected = std::mem::take(&mut work.changed_supports);
        let mut queue = VecDeque::from_iter(affected.iter().copied());
        while let Some(head) = queue.pop_front() {
            for w in self
                .users
                .get(&Token::Derived(head))
                .into_iter()
                .flat_map(|set| set.iter())
            {
                work.visit(1)?;
                if !affected.contains(&w.head) {
                    work.allocate(256)?;
                    affected.insert(w.head);
                    queue.push_back(w.head);
                }
            }
        }
        if affected.is_empty() {
            return Ok(());
        }
        for head in &affected {
            self.annotations.scores.remove(head);
        }
        self.converge(&affected, rows, factors, strata, work)?;
        // The Boolean FBF phase has established existence. Every surviving
        // direct witness must now have finite, grounded premise valuations.
        // Replace its old (score, monomial) with signed histogram deltas.
        for head in &affected {
            for w in self
                .supports
                .get(head)
                .into_iter()
                .flat_map(|set| set.iter())
            {
                let scores = product(w, rows, factors, strata, &self.annotations.scores, work)?
                    .ok_or(EngineError::Invalid("ungrounded annotated witness"))?;
                work.allocate(
                    256 + w
                        .premises
                        .len()
                        .saturating_mul(2 * size_of::<PolicyFactor>()),
                )?;
                let policy = monomial(w, rows)?;
                self.annotations
                    .bags
                    .update_default(*head, |bag| bag.replace(w, Contribution { scores, policy }))?;
            }
        }
        work.stats.annotation_keys.extend(affected);
        Ok(())
    }

    fn converge(
        &mut self,
        affected: &BTreeSet<Triple>,
        rows: &Sources,
        factors: &[Scores],
        strata: &[usize],
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        let mut wave = affected.clone();
        let mut depth = 0;
        while !wave.is_empty() {
            let mut gained = Vec::new();
            for head in wave {
                let mut best = None::<Scores>;
                for w in self
                    .supports
                    .get(&head)
                    .into_iter()
                    .flat_map(|set| set.iter())
                {
                    if let Some(candidate) =
                        product(w, rows, factors, strata, &self.annotations.scores, work)?
                    {
                        best = Some(
                            best.map_or_else(|| candidate.clone(), |old| old.choice(&candidate)),
                        );
                        // All probabilities are <=1 and all costs >=0. This
                        // short cut applies only to the disposable read index;
                        // every contribution is recorded in the bag below.
                        if best.as_ref() == Some(&Scores::one()) {
                            break;
                        }
                    }
                }
                if let Some(value) = best
                    && self.annotations.scores.get(&head) != Some(&value)
                {
                    gained.push((head, value));
                }
            }
            if gained.is_empty() {
                break;
            }
            depth += 1;
            work.depth(depth)?;
            wave = BTreeSet::new();
            for (head, value) in gained {
                self.annotations.scores.insert(head, value);
                for w in self
                    .users
                    .get(&Token::Derived(head))
                    .into_iter()
                    .flat_map(|set| set.iter())
                {
                    work.visit(1)?;
                    wave.insert(w.head);
                }
            }
        }
        Ok(())
    }
}
