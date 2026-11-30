use super::{
    EngineError, Token, Work,
    arrangement::{Map, Set},
    index::{Index, Join, Witness},
    provenance::Annotations,
};
use crate::program::{Program, Stratum, Triple};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

#[derive(Clone, Default)]
pub(super) struct Slice {
    index: Index,
    pub(super) live: Set<Triple>,
    pub(super) sources: Set<super::Source>,
    pub(super) quarantine: Option<Arc<super::conflicts::Quarantine>>,
    pub supports: Map<Triple, Set<Arc<Witness>>>,
    pub(super) users: Map<Token, Set<Arc<Witness>>>,
    pub(super) annotations: Annotations,
    // A Z-set projection exists only for heads defined by acyclic strata.
    weights: Map<Triple, i64>,
}

fn rewrite(
    tuple: &Triple,
    program: &Program,
    work: &mut Work<'_>,
) -> Result<BTreeSet<Triple>, EngineError> {
    program.try_rewrite(tuple, || {
        work.visit(1)?;
        work.allocate(2 * size_of::<Triple>())
    })
}

impl Slice {
    pub(super) fn effective(&self) -> &Self {
        self.quarantine.as_ref().map_or(self, |q| &q.effective)
    }
    #[cfg(test)]
    pub(super) fn weight(&self, key: &Triple) -> Option<i64> {
        self.weights.get(key).copied()
    }
    pub fn contains(&self, key: &Triple) -> bool {
        self.live.contains(key)
    }

    fn arrange(
        &mut self,
        p: &Program,
        t: Token,
        add: bool,
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        let tuple = t.triple();
        if p.joins_identity(tuple.predicate) && matches!(t, Token::Source(_)) {
            self.index.update_identity(t, add, work)?;
        }
        let uses = p.subscriptions(tuple.predicate);
        if uses.is_empty() {
            return Ok(());
        }
        for key in rewrite(&tuple, p, work)? {
            if !uses
                .iter()
                .any(|&(r, i)| p.rules()[r].body[i].predicate == key.predicate)
            {
                continue;
            }
            if add {
                work.allocate(640)?;
            }
            self.index.update(key, t, add);
        }
        Ok(())
    }
    fn add(&mut self, w: Witness, recursive: bool, work: &mut Work<'_>) -> Result<(), EngineError> {
        let head = w.head;
        let w = Arc::new(w);
        if !self
            .supports
            .update_default(head, |set| set.insert(w.clone()))
        {
            return Ok(());
        }
        work.derive()?;
        work.mark_support_change(head)?;
        work.allocate(128 + w.premises.len() * 160)?;
        for t in &w.premises {
            self.users.update_default(*t, |set| set.insert(w.clone()));
        }
        if !recursive {
            let weight = self
                .weights
                .get(&head)
                .copied()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or(EngineError::Invalid("Z-set weight overflow"))?;
            self.weights.insert(head, weight);
        }
        Ok(())
    }
    fn remove(
        &mut self,
        w: &Arc<Witness>,
        recursive: bool,
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        let Some(set) = self.supports.get_mut(&w.head) else {
            return Ok(());
        };
        if !set.remove(w) {
            return Ok(());
        }
        work.mark_support_change(w.head)?;
        self.annotations.retract(w, work)?;
        if set.is_empty() {
            self.supports.remove(&w.head);
        }
        work.derive()?;
        for t in &w.premises {
            if let Some(users) = self.users.get_mut(t) {
                users.remove(w);
                if users.is_empty() {
                    self.users.remove(t);
                }
            }
        }
        if !recursive {
            let weight = self
                .weights
                .get_mut(&w.head)
                .ok_or(EngineError::Invalid("missing Z-set weight"))?;
            *weight = weight
                .checked_sub(1)
                .filter(|&v| v >= 0)
                .ok_or(EngineError::Invalid("Z-set underflow"))?;
            if *weight == 0 {
                self.weights.remove(&w.head);
            }
        }
        Ok(())
    }

    /// Forward marking followed by backward support checks. Only rule
    /// instances for affected heads are inspected. Confirmation propagates
    /// from surviving boundary supports, never from an ungrounded cycle.
    fn ungrounded(
        &self,
        roots: BTreeSet<Triple>,
        stratum: &Stratum,
        work: &mut Work<'_>,
    ) -> Result<BTreeSet<Triple>, EngineError> {
        let mut suspect = roots;
        work.allocate(suspect.len().saturating_mul(96))?;
        let mut frontier: VecDeque<_> = suspect.iter().map(|&head| (head, 1)).collect();
        while let Some((head, depth)) = frontier.pop_front() {
            work.visit(1)?;
            work.depth(depth)?;
            for w in self
                .users
                .get(&Token::Derived(head))
                .into_iter()
                .flat_map(|set| set.iter())
            {
                work.visit(1)?;
                if stratum.rules.contains(&w.rule) && suspect.insert(w.head) {
                    work.allocate(96)?;
                    frontier.push_back((w.head, depth + 1));
                }
            }
        }
        // For each suspect conclusion inspect its alternative justifications
        // backwards. A witness is confirmed once every suspect premise has a
        // separately established finite proof. The (fact, time slice) table
        // bounds the process even in an SCC containing symmetric self loops.
        let mut needed = Vec::new();
        let mut waiting: BTreeMap<Triple, Vec<usize>> = BTreeMap::new();
        let mut confirmed = VecDeque::new();
        for head in &suspect {
            for w in self
                .supports
                .get(head)
                .into_iter()
                .flat_map(|set| set.iter())
            {
                work.visit(w.premises.len())?;
                let blockers: BTreeSet<_> = w
                    .premises
                    .iter()
                    .filter_map(|t| match t {
                        Token::Derived(k) if suspect.contains(k) => Some(*k),
                        _ => None,
                    })
                    .collect();
                if blockers.is_empty() {
                    confirmed.push_back((*head, 1));
                    break;
                }
                let i = needed.len();
                work.allocate(64 + blockers.len() * 64)?;
                needed.push((*head, blockers.len()));
                for k in blockers {
                    waiting.entry(k).or_default().push(i);
                }
            }
        }
        while let Some((head, depth)) = confirmed.pop_front() {
            if !suspect.remove(&head) {
                continue;
            }
            work.depth(depth)?;
            for &i in waiting.get(&head).into_iter().flatten() {
                work.visit(1)?;
                let (conclusion, left) = &mut needed[i];
                *left -= 1;
                if *left == 0 {
                    confirmed.push_back((*conclusion, depth + 1));
                }
            }
        }
        Ok(suspect)
    }

    fn dependents(
        &self,
        t: Token,
        stratum: &Stratum,
        work: &mut Work<'_>,
    ) -> Result<Vec<Arc<Witness>>, EngineError> {
        let mut out = Vec::new();
        for w in self.users.get(&t).into_iter().flat_map(|set| set.iter()) {
            work.visit(1)?;
            if stratum.rules.contains(&w.rule) {
                out.push(w.clone());
            }
        }
        Ok(out)
    }

    fn retract(
        &mut self,
        p: &Program,
        stratum: &Stratum,
        minus: &[Token],
        work: &mut Work<'_>,
    ) -> Result<BTreeSet<Triple>, EngineError> {
        let mut roots = BTreeSet::new();
        for &lost in minus {
            for w in self.dependents(lost, stratum, work)? {
                work.rule = Some(w.rule);
                roots.insert(w.head);
                self.remove(&w, stratum.recursive, work)?;
            }
        }
        let lost = if stratum.recursive {
            self.ungrounded(roots, stratum, work)?
        } else {
            roots
                .into_iter()
                .filter(|h| self.weights.get(h).is_none())
                .collect()
        };
        for &head in &lost {
            let t = Token::Derived(head);
            if stratum.recursive {
                // Also remove stale justifications of still-grounded heads.
                for w in self.dependents(t, stratum, work)? {
                    work.rule = Some(w.rule);
                    self.remove(&w, true, work)?;
                }
            }
            self.live.remove(&head);
            self.arrange(p, t, false, work)?;
        }
        Ok(lost)
    }

    fn forward(
        &mut self,
        p: &Program,
        stratum: &Stratum,
        plus: &[Token],
        excluded: &BTreeSet<Arc<Witness>>,
        work: &mut Work<'_>,
    ) -> Result<BTreeSet<Triple>, EngineError> {
        let mut gained = BTreeSet::new();
        let mut wave = plus.to_vec();
        let mut depth = 0;
        while !wave.is_empty() {
            let mut found = BTreeSet::new();
            for token in wave.drain(..) {
                // Identity re-probes are collected before the strata run. A
                // lower stratum may have retracted this anchor in the same batch.
                if let Token::Derived(head) = token
                    && !self.contains(&head)
                {
                    continue;
                }
                let tuple = token.triple();
                let subscriptions = p.subscriptions(tuple.predicate);
                if !subscriptions.iter().any(|(r, _)| stratum.rules.contains(r)) {
                    continue;
                }
                let rewrites = rewrite(&tuple, p, work)?;
                for &(ri, pos) in subscriptions {
                    if !stratum.rules.contains(&ri) {
                        continue;
                    }
                    work.rule = Some(ri);
                    let rule = &p.rules()[ri];
                    let atom = &rule.body[pos];
                    for &key in &rewrites {
                        work.visit(1)?;
                        if atom.predicate == key.predicate {
                            let mut join = Join {
                                index: &self.index,
                                rule,
                                rule_index: ri,
                                output: &mut found,
                                identity_head: p.same_as() == Some(rule.head.predicate),
                            };
                            join.anchor(pos, key, token, work)?;
                        }
                    }
                }
            }
            let mut new_heads = BTreeSet::new();
            for w in found {
                if excluded.contains(&w) {
                    continue;
                }
                work.rule = Some(w.rule);
                let head = w.head;
                self.add(w, stratum.recursive, work)?;
                if self.live.insert(head) {
                    new_heads.insert(head);
                }
            }
            if !new_heads.is_empty() {
                depth += 1;
                work.depth(depth)?;
            }
            for head in new_heads {
                let token = Token::Derived(head);
                self.arrange(p, token, true, work)?;
                gained.insert(head);
                if stratum.recursive {
                    wave.push(token);
                }
            }
        }
        Ok(gained)
    }

    pub fn apply(
        &mut self,
        p: &Program,
        minus: Vec<Token>,
        plus: Vec<Token>,
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        self.apply_except(p, minus, plus, &BTreeSet::new(), work)
    }
    pub(super) fn apply_except(
        &mut self,
        p: &Program,
        mut minus: Vec<Token>,
        mut plus: Vec<Token>,
        excluded: &BTreeSet<Arc<Witness>>,
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        for &t in &minus {
            self.arrange(p, t, false, work)?;
        }
        for &t in &plus {
            self.arrange(p, t, true, work)?;
        }
        // A newly connected pair can enable a join even when neither member's
        // ordinary facts changed. Reprobe only postings incident to this component.
        let mut anchors = BTreeSet::new();
        let mut visited = BTreeSet::new();
        for &t in &plus {
            if p.joins_identity(t.triple().predicate) && matches!(t, Token::Source(_)) {
                self.index.identity_anchors(
                    t.triple().subject,
                    &mut visited,
                    &mut anchors,
                    work,
                )?;
            }
        }
        plus.extend(anchors);
        for (i, stratum) in p.strata().iter().enumerate() {
            work.stratum = Some(i);
            let lost = self.retract(p, stratum, &minus, work)?;
            let gained = self.forward(p, stratum, &plus, excluded, work)?;
            for &head in lost.difference(&gained) {
                work.stats.touched.insert(head);
                minus.push(Token::Derived(head));
            }
            for &head in gained.difference(&lost) {
                work.stats.touched.insert(head);
                plus.push(Token::Derived(head));
            }
        }
        Ok(())
    }
}
