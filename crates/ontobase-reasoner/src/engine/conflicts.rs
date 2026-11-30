//! _sys_conflicts is a projection over grounded evidence at a pinned commit.
//! Detection reads the unrestricted closure; only the effective view feeds
//! publication, proof enumeration and user-facing reasoning.
mod diagnostic;
use super::{Budget, Engine, EngineError, Slice, Source, Span, Token, Work, index::Witness};
use crate::{
    explain::{Evidence, ProofNode},
    program::{Program, Triple, object_node},
    semiring::Dyadic,
};
pub use ontobase_traits::{ConflictKind, ConflictPolicy, ConflictRecord};
use ontobase_traits::{FactRecord, NodeId, TimestampNs, ValidInterval};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    ops::Bound::{Excluded, Unbounded},
    sync::Arc,
};

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Ground {
    Stated(Source),
    Inferred(Arc<Witness>),
}

/// Distinct finite groundings of one physical assertion or one rule instance.
/// Proof identities remain in the original witness bag.
struct Route {
    leaves: Vec<Source>,
    confidence: Dyadic,
    start: i64,
}

struct Claim {
    ground: Ground,
    routes: Vec<Route>,
    mode: ConflictPolicy,
    policy_evidence: Option<Vec<Source>>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Diagnostic {
    kind: ConflictKind,
    left: Triple,
    right: Triple,
    policy: ConflictPolicy,
    quarantined: [bool; 2],
    leaves: [Vec<Source>; 2],
}

#[derive(Clone, Default)]
pub(super) struct Quarantine {
    pub(super) effective: Slice,
    blocked: BTreeSet<Source>,
    diagnostics: BTreeSet<Diagnostic>,
}

fn incompatible(
    engine: &Engine,
    program: &Program,
    left: Triple,
    right: Triple,
    at: i64,
    work: &mut Work<'_>,
) -> Result<Option<ConflictKind>, EngineError> {
    if left.predicate == program.conflict_type_predicate()
        && let (Some(NodeId::Concept(a)), Some(NodeId::Concept(b))) =
            (object_node(left.object), object_node(right.object))
    {
        let (a, b) = (
            u64::from_be_bytes(a.to_be_bytes()),
            u64::from_be_bytes(b.to_be_bytes()),
        );
        if program.disjoint_classes().contains(&(a.min(b), a.max(b))) {
            return Ok(Some(ConflictKind::DisjointClasses));
        }
    }
    if left.object == right.object || !program.functional_predicates().contains(&left.predicate) {
        return Ok(None);
    }
    if let (Some(a), Some(b)) = (object_node(left.object), object_node(right.object))
        && engine.equivalence.equivalent(a, b, at, work)?
    {
        return Ok(None);
    }
    Ok(Some(ConflictKind::FunctionalProperty))
}

impl Engine {
    pub(super) fn witness_validity(
        &self,
        witness: &Arc<Witness>,
        at: TimestampNs,
        valid: ValidInterval,
        work: &mut Work<'_>,
    ) -> Result<ValidInterval, EngineError> {
        let visible = |s: &Slice| {
            s.effective()
                .supports
                .get(&witness.head)
                .is_some_and(|w| w.contains(witness))
        };
        let mut lo = valid.start();
        let mut hi = valid.end();
        let Some((&current, _)) = self.slices.range(..=at.0).next_back() else {
            return Err(EngineError::Invalid("missing conflict proof slice"));
        };
        let mut boundary = current;
        for (&previous, s) in self.slices.range(..current).rev() {
            work.visit(1)?;
            if boundary <= lo.0 {
                break;
            }
            if !visible(s) {
                lo = TimestampNs(boundary);
                break;
            }
            boundary = previous;
        }
        for (&next, s) in self.slices.range((Excluded(current), Unbounded)) {
            work.visit(1)?;
            if hi.is_some_and(|end| end.0 <= next) {
                break;
            }
            if !visible(s) {
                hi = Some(TimestampNs(next));
                break;
            }
        }
        ValidInterval::new(lo, hi)
            .map_err(|_| EngineError::Invalid("invalid effective proof interval"))
    }

    fn derived_claims(
        &self,
        raw: &Slice,
        triple: Triple,
        program: &Program,
        work: &mut Work<'_>,
    ) -> Result<Vec<Arc<Claim>>, EngineError> {
        let mut grounds = BTreeMap::<Arc<Witness>, Vec<Route>>::new();
        for tree in self.raw_trees(raw, triple, work)? {
            let rule = self
                .rule_names
                .binary_search_by(|r| r.as_str().cmp(&tree.rule))
                .map_err(|_| EngineError::Invalid("unknown conflict proof rule"))?;
            let premises = tree
                .premises
                .iter()
                .map(|e| match e {
                    Evidence::Stated(row) => Token::Source(Source::from(row.as_ref())),
                    Evidence::Inferred(node) => Token::Derived(node.conclusion),
                })
                .collect();
            let witness = Arc::new(Witness {
                head: triple,
                rule,
                premises,
            });
            let route = proof_route(&tree, work)?;
            grounds.entry(witness).or_default().push(route);
        }
        grounds
            .into_iter()
            .map(|(witness, routes)| self.claim(Ground::Inferred(witness), routes, program, work))
            .collect()
    }

    fn claim(
        &self,
        ground: Ground,
        routes: Vec<Route>,
        program: &Program,
        work: &mut Work<'_>,
    ) -> Result<Arc<Claim>, EngineError> {
        let mut mode = None;
        let mut mixed = false;
        for source in routes.iter().flat_map(|r| &r.leaves) {
            work.visit(1)?;
            let row = self
                .stated
                .get(source)
                .ok_or(EngineError::Invalid("missing conflict premise"))?;
            let policy = program.conflict_policy(&row.handle.namespace);
            mixed |= mode.is_some_and(|previous| previous != policy);
            mode = Some(policy);
        }
        let policy_evidence = if mixed {
            let mut all = BTreeSet::new();
            for &slot in routes.iter().flat_map(|r| &r.leaves) {
                work.visit(1)?;
                if all.insert(slot) {
                    work.allocate(96)?;
                }
            }
            Some(all.into_iter().collect())
        } else {
            None
        };
        Ok(Arc::new(Claim {
            ground,
            routes,
            mode: if mixed {
                ConflictPolicy::QuarantineBoth
            } else {
                mode.unwrap_or_default()
            },
            policy_evidence,
        }))
    }

    pub(super) fn evaluate_constraints(
        &self,
        program: &Program,
        raw: &Slice,
        at: i64,
        work: &mut Work<'_>,
    ) -> Result<Option<Arc<Quarantine>>, EngineError> {
        // First compare logical keys. Enumerating finite proofs of every
        // non-conflicting recursive head would turn the common case exponential.
        let mut groups = BTreeMap::new();
        let tokens = raw
            .sources
            .iter()
            .copied()
            .map(Token::Source)
            .chain(raw.live.iter().copied().map(Token::Derived));
        for token in tokens {
            work.visit(1)?;
            let physical = token.triple();
            if !program.governs(physical.predicate) {
                continue;
            }
            for key in program.try_rewrite(&physical, || work.visit(1))? {
                if key.predicate == program.conflict_type_predicate()
                    || program.functional_predicates().contains(&key.predicate)
                {
                    work.allocate(160)?;
                    groups
                        .entry((
                            self.equivalence.representative(key.subject, at),
                            key.predicate,
                        ))
                        .or_insert_with(BTreeMap::new)
                        .entry(key)
                        .or_insert_with(BTreeSet::new)
                        .insert(token);
                }
            }
        }
        let mut quarantine = Quarantine::default();
        let mut denied = BTreeSet::new();
        let mut cache = BTreeMap::new();
        for claims in groups.values() {
            for (left, left_tokens) in claims {
                for (right, right_tokens) in claims.range((Excluded(*left), Unbounded)) {
                    work.visit(1)?;
                    let Some(kind) = incompatible(self, program, *left, *right, at, work)? else {
                        continue;
                    };
                    for token in left_tokens.iter().chain(right_tokens.iter()) {
                        if let std::collections::btree_map::Entry::Vacant(entry) =
                            cache.entry(*token)
                        {
                            let proofs = match *token {
                                Token::Derived(head) => {
                                    self.derived_claims(raw, head, program, work)?
                                }
                                Token::Source(source) => {
                                    let row = self
                                        .stated
                                        .get(&source)
                                        .ok_or(EngineError::Invalid("missing constraint input"))?;
                                    let route = Route {
                                        leaves: vec![source],
                                        confidence: Dyadic::from_confidence(row.confidence),
                                        start: source.start,
                                    };
                                    vec![self.claim(
                                        Ground::Stated(source),
                                        vec![route],
                                        program,
                                        work,
                                    )?]
                                }
                            };
                            entry.insert(proofs);
                        }
                    }
                    let path =
                        self.equivalence
                            .path_between(left.subject, right.subject, at, work)?;
                    for a in left_tokens.iter().flat_map(|t| &cache[t]) {
                        for b in right_tokens.iter().flat_map(|t| &cache[t]) {
                            work.visit(1)?;
                            quarantine.resolve(
                                kind,
                                [*left, *right],
                                [a, b],
                                &path,
                                &mut denied,
                                work,
                            )?;
                        }
                    }
                }
            }
        }
        if quarantine.diagnostics.is_empty() {
            return Ok(None);
        }
        // Reground from surviving evidence. In particular a recursive cycle
        // can never keep its old score or proof after its only boundary loses.
        let mut plus = Vec::new();
        for source in raw.sources.iter() {
            work.visit(1)?;
            if !quarantine.blocked.contains(source) {
                work.allocate(size_of::<Token>())?;
                plus.push(Token::Source(*source));
            }
        }
        quarantine
            .effective
            .apply_except(program, vec![], plus, &denied, work)?;
        quarantine.effective.refresh_provenance(
            &self.stated,
            &self.factors,
            &self.rule_strata,
            &[],
            work,
        )?;
        Ok(Some(Arc::new(quarantine)))
    }

    pub(crate) fn source_quarantined(&self, row: &FactRecord, at: TimestampNs) -> bool {
        self.slices
            .range(..=at.0)
            .next_back()
            .and_then(|(_, s)| s.quarantine.as_deref())
            .is_some_and(|q| q.blocked.contains(&Source::from(row)))
    }

    /// Maximal contiguous surviving portions of the original Stated slot.
    /// A point request returns the containing portion with its exact boundaries.
    pub(crate) fn unquarantined_intervals(
        &self,
        row: &FactRecord,
        at: Option<TimestampNs>,
        work: &mut Work<'_>,
    ) -> Result<Vec<ValidInterval>, EngineError> {
        let start = row.valid.start();
        let end = row.valid.end();
        if at.is_some_and(|t| t < start || end.is_some_and(|e| t >= e)) {
            return Ok(vec![]);
        }
        if !self.has_constraints {
            return Ok(vec![row.valid]);
        }
        let mut out = Vec::new();
        let source = Source::from(row);
        let mut opening = (!self.source_quarantined(row, start)).then_some(start);
        let mut finish =
            |lo, hi: Option<TimestampNs>, work: &mut Work<'_>| -> Result<(), EngineError> {
                if at.is_none_or(|t| t >= lo && hi.is_none_or(|end| t < end)) {
                    work.allocate(size_of::<ValidInterval>())?;
                    out.push(
                        ValidInterval::new(lo, hi).map_err(|_| {
                            EngineError::Invalid("invalid Stated projection interval")
                        })?,
                    );
                }
                Ok(())
            };
        for (&point, slice) in self
            .slices
            .range((Excluded(start.0), end.map_or(Unbounded, |t| Excluded(t.0))))
        {
            work.visit(1)?;
            let blocked = slice
                .quarantine
                .as_ref()
                .is_some_and(|q| q.blocked.contains(&source));
            let point = TimestampNs(point);
            match (opening, blocked) {
                (Some(lo), true) => {
                    finish(lo, Some(point), work)?;
                    opening = None;
                }
                (None, false) => opening = Some(point),
                _ => {}
            }
        }
        if let Some(lo) = opening {
            finish(lo, end, work)?;
        }
        Ok(out)
    }
}

fn proof_route(tree: &ProofNode, work: &mut Work<'_>) -> Result<Route, EngineError> {
    let mut leaves = BTreeSet::new();
    let mut confidence = Dyadic::from_confidence(tree.weight.confidence);
    let mut todo: Vec<_> = tree.premises.iter().collect();
    while let Some(e) = todo.pop() {
        work.visit(1)?;
        let factor = match e {
            Evidence::Stated(r) => {
                if leaves.insert(Source::from(r.as_ref())) {
                    work.allocate(96)?;
                }
                r.confidence
            }
            Evidence::Inferred(n) => {
                todo.extend(&n.premises);
                n.weight.confidence
            }
        };
        confidence = confidence.checked_mul(&Dyadic::from_confidence(factor))?;
    }
    Ok(Route {
        leaves: leaves.into_iter().collect(),
        confidence,
        start: tree.valid.start().0,
    })
}

impl Claim {
    fn decisive(&self, policy: ConflictPolicy) -> Vec<&Route> {
        let cmp = |a: &Route, b: &Route| match policy {
            ConflictPolicy::PreferHigherConfidence => a.confidence.cmp(&b.confidence),
            ConflictPolicy::PreferLatestValid => a.start.cmp(&b.start),
            _ => Ordering::Equal,
        };
        let best = self.routes.iter().max_by(|a, b| cmp(a, b));
        self.routes
            .iter()
            .filter(|r| best.is_some_and(|best| cmp(r, best).is_eq()))
            .collect()
    }
    fn diagnostic_leaves<'a>(&'a self, route: &'a Route) -> &'a [Source] {
        self.policy_evidence.as_deref().unwrap_or(&route.leaves)
    }
}

impl Quarantine {
    fn resolve(
        &mut self,
        kind: ConflictKind,
        keys: [Triple; 2],
        claims: [&Claim; 2],
        subject_path: &[Source],
        denied: &mut BTreeSet<Arc<Witness>>,
        work: &mut Work<'_>,
    ) -> Result<(), EngineError> {
        let [a, b] = claims;
        let policy = if a.mode == b.mode {
            a.mode
        } else {
            ConflictPolicy::QuarantineBoth
        };
        work.visit(a.routes.len().saturating_add(b.routes.len()))?;
        work.allocate(
            a.routes
                .len()
                .saturating_add(b.routes.len())
                .saturating_mul(size_of::<&Route>()),
        )?;
        let a_best = a.decisive(policy);
        let b_best = b.decisive(policy);
        for x in &a_best {
            for y in &b_best {
                work.visit(1)?;
                let order = match policy {
                    ConflictPolicy::PreferHigherConfidence => x.confidence.cmp(&y.confidence),
                    ConflictPolicy::PreferLatestValid => x.start.cmp(&y.start),
                    _ => Ordering::Equal,
                };
                let quarantined = [!order.is_gt(), !order.is_lt()];
                for (claim, block) in claims.iter().zip(quarantined) {
                    if block {
                        match &claim.ground {
                            Ground::Stated(s) => {
                                self.blocked.insert(*s);
                            }
                            Ground::Inferred(w) => {
                                denied.insert(w.clone());
                            }
                        }
                    }
                }
                let [left, right] = [a.diagnostic_leaves(x), b.diagnostic_leaves(y)];
                work.allocate(192usize.saturating_add(
                    64usize.saturating_mul(left.len().saturating_add(right.len())),
                ))?;
                let mut leaves = [left.to_vec(), right.to_vec()];
                if !subject_path.is_empty() {
                    work.visit(subject_path.len())?;
                    work.allocate(subject_path.len().saturating_mul(size_of::<Source>()))?;
                    // The right assertion is applicable to the left subject
                    // through these edges. Their own claims remain usable.
                    leaves[1].extend_from_slice(subject_path);
                    leaves[1].sort_unstable();
                    leaves[1].dedup();
                }
                self.diagnostics.insert(Diagnostic {
                    kind,
                    left: keys[0],
                    right: keys[1],
                    policy,
                    quarantined,
                    leaves,
                });
            }
        }
        Ok(())
    }
}
