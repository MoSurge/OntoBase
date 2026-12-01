use super::{Budget, Engine, EngineError, Source, Token, Work, slice::Slice};
use crate::{
    explain::{
        Evidence, ExplainOptions, Explanation, PolicyAtom, PolicyMonomial, ProbabilityScope,
        ProofNode, RankedProof, ScoreOrder, WeightedProbability,
    },
    program::Triple,
    semiring::{Dyadic, Scores},
    wmc,
};
use ontobase_traits::{FactHandle, FactId, FactRecord, TimestampNs, TrustTier, ValidInterval};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// The same conclusion can occur in sibling subtrees with different proofs.
/// Only repeating it on the current ancestry would turn an explanation into a walk around a cycle.
struct Trees<'a, F> {
    engine: &'a Engine,
    slice: &'a Slice,
    allowed: F,
    ancestors: BTreeSet<Triple>,
    visible_head: Option<&'a dyn Fn(Triple) -> Result<bool, EngineError>>,
    // A public proof is valid only while each of its grounded witnesses
    // survives quarantine. Raw detection enumerates the unrestricted closure.
    visible_at: Option<TimestampNs>,
}
impl<F: Fn(Source, &FactHandle) -> bool> Trees<'_, F> {
    fn expand(
        &mut self,
        key: Triple,
        work: &mut Work<'_>,
    ) -> Result<Vec<Arc<ProofNode>>, EngineError> {
        work.visit(1)?;
        if let Some(check) = self.visible_head
            && !check(key)?
        {
            return Ok(Vec::new());
        }
        if !self.ancestors.insert(key) {
            return Ok(Vec::new());
        }
        work.depth(self.ancestors.len())?;
        if self.ancestors.len() > 128 {
            return Err(EngineError::Budget {
                resource: "proof depth",
                limit: 128,
                used: 129,
                stratum: None,
                rule: None,
            });
        }
        work.allocate(64)?;
        let mut trees = Vec::new();
        for witness in self
            .slice
            .supports
            .get(&key)
            .into_iter()
            .flat_map(|s| s.iter())
        {
            work.visit(1)?;
            work.allocate(
                witness
                    .premises
                    .len()
                    .saturating_mul(size_of::<Vec<Evidence>>() + size_of::<usize>()),
            )?;
            let mut children = Vec::with_capacity(witness.premises.len());
            // Reject a forbidden direct premise before expanding its siblings.
            let mut visible = true;
            for token in &witness.premises {
                work.visit(1)?;
                if let Token::Source(s) = token {
                    let row = self
                        .engine
                        .stated
                        .get(s)
                        .ok_or(EngineError::Invalid("missing explicit premise"))?;
                    if !(self.allowed)(*s, &row.handle) {
                        visible = false;
                        break;
                    }
                }
            }
            if !visible {
                continue;
            }
            for token in &witness.premises {
                let choices = match token {
                    Token::Source(s) => vec![Evidence::Stated(
                        self.engine
                            .stated
                            .get(s)
                            .ok_or(EngineError::Invalid("missing explicit premise"))?
                            .clone(),
                    )],
                    Token::Derived(head) => {
                        let sub = self.expand(*head, work)?;
                        work.allocate(sub.len().saturating_mul(size_of::<Evidence>()))?;
                        sub.into_iter().map(Evidence::Inferred).collect()
                    }
                };
                if choices.is_empty() {
                    visible = false;
                    break;
                }
                children.push(choices);
            }
            if !visible {
                continue;
            }
            let name = self
                .engine
                .rule_names
                .get(witness.rule)
                .ok_or(EngineError::Invalid("unknown witness rule"))?;
            let weight = self.engine.rule_weight(witness.rule)?;
            // Enumerate combinations in deterministic body order with an odometer.
            // Each result keeps references to shared child proofs.
            let mut indices = vec![0; children.len()];
            loop {
                work.derive()?;
                work.visit(children.len())?;
                work.allocate(160 + name.len() + children.len() * size_of::<Evidence>())?;
                let premises: Vec<_> = children
                    .iter()
                    .zip(&indices)
                    .map(|(choices, &i)| choices[i].clone())
                    .collect();
                let mut valid = intersection(&premises)?;
                if let Some(at) = self.visible_at {
                    valid = self.engine.witness_validity(witness, at, valid, work)?;
                }
                trees.push(Arc::new(ProofNode {
                    conclusion: key,
                    rule: name.as_str().into(),
                    weight,
                    premises,
                    valid,
                }));
                let mut carry = true;
                for (i, choices) in indices.iter_mut().zip(&children).rev() {
                    *i += 1;
                    if *i < choices.len() {
                        carry = false;
                        break;
                    }
                    *i = 0;
                }
                if carry {
                    break;
                }
            }
        }
        self.ancestors.remove(&key);
        Ok(trees)
    }
}

fn intersection(premises: &[Evidence]) -> Result<ValidInterval, EngineError> {
    let mut start = TimestampNs(i64::MIN);
    let mut end = None;
    for premise in premises {
        let interval = match premise {
            Evidence::Stated(f) => f.valid,
            Evidence::Inferred(n) => n.valid,
        };
        start = start.max(interval.start());
        if let Some(t) = interval.end() {
            end = Some(end.map_or(t, |other: TimestampNs| other.min(t)));
        }
    }
    ValidInterval::new(start, end).map_err(|_| EngineError::Invalid("inconsistent proof interval"))
}

fn summarize(
    tree: Arc<ProofNode>,
    work: &mut Work<'_>,
) -> Result<(RankedProof, PolicyMonomial), EngineError> {
    let mut leaves = BTreeSet::new();
    let mut policy = PolicyMonomial::new();
    let mut scores = Scores::from_rule(tree.weight);
    let mut trust = TrustTier::SystemVerified;
    let mut stack: Vec<_> = tree.premises.iter().collect();
    while let Some(part) = stack.pop() {
        work.visit(1)?;
        match part {
            Evidence::Inferred(node) => {
                scores = scores.product(&Scores::from_rule(node.weight))?;
                stack.extend(&node.premises);
            }
            Evidence::Stated(row) => {
                let h = &row.handle;
                scores = scores.product(&Scores::from_confidence(row.confidence))?;
                trust = trust.combine(h.trust);
                leaves.insert(h.id);
                policy.insert(PolicyAtom::Namespace(h.namespace.clone()));
                work.visit(h.policy_tags.len())?;
                work.allocate(96usize.saturating_mul(1 + h.policy_tags.len()))?;
                for tag in h.policy_tags.iter() {
                    policy.insert(PolicyAtom::Tag {
                        namespace: h.namespace.clone(),
                        tag: tag.clone(),
                    });
                }
            }
        }
    }
    Ok((
        RankedProof {
            tree,
            leaves: leaves.into_iter().collect(),
            scores,
            trust,
        },
        policy,
    ))
}

fn selected_probability(proofs: &[RankedProof], budget: &Budget) -> Result<Dyadic, EngineError> {
    let mut weights = Vec::new();
    let mut events = BTreeMap::<FactId, usize>::new();
    let mut formula = Vec::new();
    let mut work = Work::new(budget);
    for proof in proofs {
        let mut term = BTreeSet::new();
        let mut todo: Vec<_> = proof.tree.premises.iter().collect();
        while let Some(item) = todo.pop() {
            work.visit(1)?;
            match item {
                Evidence::Inferred(node) => todo.extend(&node.premises),
                Evidence::Stated(row) => {
                    let p = Dyadic::from_confidence(row.confidence);
                    let id = match events.get(&row.handle.id) {
                        Some(&id) if weights[id] == p => id,
                        Some(_) => {
                            return Err(EngineError::Invalid(
                                "one probability event has conflicting weights",
                            ));
                        }
                        None => {
                            work.allocate(160)?;
                            let id = weights.len();
                            weights.push(p);
                            events.insert(row.handle.id, id);
                            id
                        }
                    };
                    if term.insert(id) {
                        work.allocate(48)?;
                    }
                }
            }
        }
        formula.push(term.into_iter().collect());
    }
    wmc::probability(&formula, &weights, &work.remaining())
}

/// The visible business-time certificate is exactly the selected instant,
/// including in nested proofs. Snapshot-local projections never mutate stored evidence.
fn clip_tree(
    tree: &mut Arc<ProofNode>,
    at: TimestampNs,
    work: &mut Work<'_>,
) -> std::result::Result<(), EngineError> {
    work.visit(1)?;
    work.allocate(
        size_of::<ProofNode>() + tree.premises.len().saturating_mul(size_of::<Evidence>()),
    )?;
    let node = Arc::make_mut(tree);
    node.valid = ValidInterval::at(at);
    for premise in &mut node.premises {
        match premise {
            Evidence::Inferred(child) => clip_tree(child, at, work)?,
            Evidence::Stated(row) => {
                work.visit(1)?;
                work.allocate(size_of::<FactRecord>())?;
                Arc::make_mut(row).valid = ValidInterval::at(at);
            }
        }
    }
    Ok(())
}

impl Engine {
    /// Enumerate finite grounded explanations from the unsuppressed slice.
    /// Constraint detection and propagation deliberately use different views.
    pub(super) fn raw_trees(
        &self,
        slice: &Slice,
        key: Triple,
        work: &mut Work<'_>,
    ) -> Result<Vec<Arc<ProofNode>>, EngineError> {
        Trees {
            engine: self,
            slice,
            allowed: |_: Source, _: &FactHandle| true,
            ancestors: BTreeSet::new(),
            visible_head: None,
            visible_at: None,
        }
        .expand(key, work)
    }

    /// Return only caller-authorized elementary proofs. Internal unfiltered
    /// score projections do not participate in this operation.
    pub fn explain_authorized(
        &self,
        key: Triple,
        at: TimestampNs,
        allowed: impl Fn(&FactHandle) -> bool,
        options: &ExplainOptions,
        budget: &Budget,
    ) -> Result<Option<Explanation>, EngineError> {
        self.explain_slots(key, at, |_, h| allowed(h), options, budget)
    }
    /// Retrieval needs one stable grounded witness, irrespective of the
    /// scores or multiplicity of other derivations. Reuse the quarantine-aware
    /// elementary-tree enumerator and debit the caller's shared proof budget.
    pub(crate) fn retrieval_proof(
        &self,
        key: Triple,
        at: TimestampNs,
        allowed: impl Fn(Source, &FactHandle) -> bool,
        visible_head: &dyn Fn(Triple) -> Result<bool, EngineError>,
        work: &mut Work<'_>,
    ) -> Result<Option<Arc<ProofNode>>, EngineError> {
        let Some(slice) = self.slice_at(at) else {
            return Ok(None);
        };
        let proofs = Trees {
            engine: self,
            slice,
            allowed,
            ancestors: BTreeSet::new(),
            visible_head: Some(visible_head),
            visible_at: self.has_constraints.then_some(at),
        }
        .expand(key, work)?;
        let mut proof = proofs.into_iter().find(|p| p.valid.contains(at));
        if let Some(tree) = &mut proof {
            clip_tree(tree, at, work)?;
        }
        Ok(proof)
    }
    pub(crate) fn explain_slots(
        &self,
        key: Triple,
        at: TimestampNs,
        allowed: impl Fn(Source, &FactHandle) -> bool,
        options: &ExplainOptions,
        budget: &Budget,
    ) -> Result<Option<Explanation>, EngineError> {
        self.explain_with_work(key, at, allowed, options, None, &mut Work::new(budget))
    }
    pub(crate) fn explain_with_work(
        &self,
        key: Triple,
        at: TimestampNs,
        allowed: impl Fn(Source, &FactHandle) -> bool,
        options: &ExplainOptions,
        visible_head: Option<&dyn Fn(Triple) -> Result<bool, EngineError>>,
        work: &mut Work<'_>,
    ) -> Result<Option<Explanation>, EngineError> {
        if options.top_k == 0 {
            return Err(EngineError::Invalid("top_k must be positive"));
        }
        let Some(slice) = self.slice_at(at) else {
            return Ok(None);
        };
        let mut enumerator = Trees {
            engine: self,
            slice,
            allowed,
            ancestors: BTreeSet::new(),
            visible_head,
            visible_at: self.has_constraints.then_some(at),
        };
        let trees = enumerator.expand(key, work)?;
        let floor = options.min_confidence.map(Dyadic::from_confidence);
        let mut scores: Option<Scores> = None;
        let mut score_counts = BTreeMap::<Scores, u64>::new();
        let mut proofs = Vec::new();
        let mut monomial_counts = BTreeMap::<PolicyMonomial, u64>::new();
        let mut complete = true;
        for tree in trees {
            let (proof, term) = summarize(tree, work)?;
            if floor
                .as_ref()
                .is_some_and(|floor| proof.scores.viterbi < *floor)
            {
                complete = false;
                continue;
            }
            let count = monomial_counts.entry(term).or_default();
            *count = count
                .checked_add(1)
                .ok_or(EngineError::Invalid("policy count overflow"))?;
            let count = score_counts.entry(proof.scores.clone()).or_default();
            *count = count
                .checked_add(1)
                .ok_or(EngineError::Invalid("score count overflow"))?;
            scores = Some(scores.map_or_else(|| proof.scores.clone(), |s| s.choice(&proof.scores)));
            proofs.push(proof);
        }
        let Some(scores) = scores else {
            return Ok(None);
        };
        work.visit(
            proofs
                .len()
                .saturating_mul(1 + proofs.len().ilog2() as usize),
        )?;
        proofs.sort_by(|a, b| match options.order {
            ScoreOrder::Viterbi => b.scores.viterbi.cmp(&a.scores.viterbi),
            ScoreOrder::Godel => b.scores.godel.cmp(&a.scores.godel),
            ScoreOrder::Tropical => a.scores.tropical.cmp(&b.scores.tropical),
        });
        complete &= proofs.len() <= options.top_k;
        proofs.truncate(options.top_k);
        // Debit disclosure before handing the entire remaining allowance to WMC.
        if visible_head.is_some() {
            for proof in &mut proofs {
                clip_tree(&mut proof.tree, at, work)?;
            }
        }
        // Subset absorption is valid for presentation after checking every
        // contributing concrete proof with the caller's evaluator.
        let mut terms: Vec<_> = monomial_counts.keys().collect();
        terms.sort_by_key(|t| t.len());
        let mut monomials = Vec::<PolicyMonomial>::new();
        for term in terms {
            let mut covered = false;
            for prior in &monomials {
                work.visit(1 + prior.len())?;
                if prior.is_subset(term) {
                    covered = true;
                    break;
                }
            }
            if !covered {
                monomials.push(term.clone());
            }
        }
        let probability = if options.exact_probability {
            let value = selected_probability(&proofs, &work.remaining())?;
            Some(WeightedProbability {
                value,
                scope: if complete {
                    ProbabilityScope::AllAuthorized
                } else {
                    ProbabilityScope::SelectedProofs
                },
            })
        } else {
            None
        };
        work.visit(0)?;
        Ok(Some(Explanation {
            scores,
            score_counts: score_counts.into_iter().collect(),
            proofs,
            monomials,
            monomial_counts,
            complete,
            probability,
        }))
    }
}
