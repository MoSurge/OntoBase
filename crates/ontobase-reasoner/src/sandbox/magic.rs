//! Tabled magic predicates with bound arguments (bf, fb, bb). A suspended
//! rule suffix subscribes to the answers of its next bound atom. New answers
//! resume just those suffixes, including recursive calls to an existing table.
use super::*;
use crate::program::{Atom, Term};
use std::{collections::VecDeque, future::poll_fn, task::Poll};

type Bindings = BTreeMap<u8, EncodedValue>;
fn bind(term: Term, v: Option<EncodedValue>, env: &mut Bindings) -> bool {
    let Some(v) = v else { return true };
    match term {
        Term::Const(c) => c == v,
        Term::Var(n) => env.insert(n, v).is_none_or(|old| old == v),
    }
}
fn value(term: Term, env: &Bindings) -> Option<EncodedValue> {
    match term {
        Term::Const(c) => Some(c),
        Term::Var(n) => env.get(&n).copied(),
    }
}
fn pattern(atom: Atom, env: &Bindings) -> Demand {
    Demand {
        predicate: atom.predicate,
        subject: value(atom.subject, env),
        object: value(atom.object, env),
    }
}
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
struct Suffix {
    // None propagates forward from an edited premise towards a constraint.
    result: Option<Demand>,
    rule: usize,
    todo: Vec<usize>,
    env: Bindings,
}
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
struct Waiter {
    suffix: Suffix,
    atom: Atom,
}
enum Event {
    Need(Demand),
    Bind(Suffix),
    Answer(Demand, Triple),
    Impact(Triple),
}

struct Magic<'a> {
    program: &'a Program,
    demands: BTreeSet<Demand>,
    suffixes: BTreeSet<Suffix>,
    answers: BTreeMap<Demand, BTreeSet<Triple>>,
    waiting: BTreeMap<Demand, BTreeSet<Waiter>>,
    queue: VecDeque<Event>,
    observed: BTreeSet<Triple>,
    equal: BTreeMap<EncodedValue, BTreeSet<EncodedValue>>,
    // For an equality-aware bound join, the same logical demand can have
    // several physical lookup keys. The proof kernel retains the actual edge
    // evidence for authorization; this discovery index may overapproximate.
    primary: BTreeSet<Demand>,
    aliases: BTreeMap<Demand, BTreeSet<Demand>>,
    constraint_rules: BTreeSet<usize>,
    impacted: BTreeSet<Triple>,
    incident: BTreeSet<Demand>,
    changed_members: BTreeSet<EncodedValue>,
}
impl Magic<'_> {
    fn need(&mut self, d: Demand, limits: &mut Limits) -> Result<()> {
        if d.subject.is_none() && d.object.is_none() {
            return Err(Error::Unsupported {
                operation: "unbound Magic Sets component",
            });
        }
        self.enqueue(d, limits)?;
        if self.program.same_as().is_some()
            && Some(d.predicate) != self.program.same_as()
            && self.primary.insert(d)
        {
            for v in [d.subject, d.object].into_iter().flatten() {
                self.equality(v, limits)?;
            }
            self.expand(d, limits)?;
        }
        Ok(())
    }
    fn enqueue(&mut self, d: Demand, limits: &mut Limits) -> Result<()> {
        if self.demands.insert(d) {
            limits.charge(1, 256)?;
            self.queue.push_back(Event::Need(d));
        }
        Ok(())
    }
    fn suffix(&mut self, s: Suffix, limits: &mut Limits) -> Result<()> {
        let bytes = 256 + s.todo.len() * size_of::<usize>() + s.env.len() * 96;
        if self.suffixes.insert(s.clone()) {
            limits.charge(1, bytes.saturating_mul(2))?;
            self.queue.push_back(Event::Bind(s));
        }
        Ok(())
    }
    fn emit(&mut self, d: Option<Demand>, t: Triple, limits: &mut Limits) -> Result<()> {
        for l in self
            .program
            .try_rewrite(&t, || limits.charge(1, 2 * size_of::<Triple>()))?
        {
            self.observe(l, limits)?;
            if let Some(d) = d {
                if !d.matches(l) {
                    continue;
                }
                self.answer(d, l, limits)?;
            } else if self.impacted.insert(l) {
                limits.charge(1, 128)?;
                self.queue.push_back(Event::Impact(l));
            }
        }
        Ok(())
    }
    fn equality_impact(&mut self, v: EncodedValue, limits: &mut Limits) -> Result<()> {
        if !self.changed_members.insert(v) {
            return Ok(());
        }
        let mut roles = self.program.functional_predicates().clone();
        if !self.program.disjoint_classes().is_empty() {
            // Equality between two subjects may join formerly disjoint type claims.
            self.need(
                Demand {
                    predicate: self.program.conflict_type_predicate(),
                    subject: Some(v),
                    object: None,
                },
                limits,
            )?;
        }
        for &ri in &self.constraint_rules {
            for atom in &self.program.rules()[ri].body {
                limits.charge(1, 0)?;
                roles.insert(atom.predicate);
            }
        }
        for p in roles {
            for (s, o) in [(Some(v), None), (None, Some(v))] {
                let d = Demand {
                    predicate: p,
                    subject: s,
                    object: o,
                };
                self.need(d, limits)?;
                if self.incident.insert(d) {
                    for t in self.answers.get(&d).cloned().unwrap_or_default() {
                        self.emit(None, t, limits)?;
                    }
                }
            }
        }
        self.equality(v, limits)
    }
    fn propagate(&mut self, t: Triple, limits: &mut Limits) -> Result<()> {
        if Some(t.predicate) == self.program.same_as() {
            for v in [EncodedValue::node(t.subject), t.object] {
                for v in members(Some(v), &self.equal, limits)?.into_iter().flatten() {
                    self.equality_impact(v, limits)?;
                }
            }
        }
        for &(ri, pos) in self.program.subscriptions(t.predicate) {
            if !self.constraint_rules.contains(&ri) {
                continue;
            }
            limits.charge(1, 0)?;
            let rule = &self.program.rules()[ri];
            let atom = rule.body[pos];
            if t.predicate != atom.predicate {
                continue;
            }
            let mut env = Bindings::new();
            if bind(atom.subject, Some(EncodedValue::node(t.subject)), &mut env)
                && bind(atom.object, Some(t.object), &mut env)
            {
                self.suffix(
                    Suffix {
                        result: None,
                        rule: ri,
                        todo: (0..rule.body.len()).filter(|&i| i != pos).collect(),
                        env,
                    },
                    limits,
                )?;
            }
        }
        Ok(())
    }
    fn answer(&mut self, d: Demand, t: Triple, limits: &mut Limits) -> Result<()> {
        if self.answers.entry(d).or_default().insert(t) {
            limits.charge(1, 256)?;
            limits.derive(1)?;
            self.queue.push_back(Event::Answer(d, t));
        }
        Ok(())
    }
    fn alias_answer(&mut self, d: Demand, t: Triple, limits: &mut Limits) -> Result<()> {
        self.answer(
            d,
            Triple {
                subject: d.subject.and_then(node).unwrap_or(t.subject),
                object: d.object.unwrap_or(t.object),
                ..t
            },
            limits,
        )
    }
    fn equality(&mut self, v: EncodedValue, limits: &mut Limits) -> Result<()> {
        if let Some(p) = self.program.same_as()
            && node(v).is_some()
        {
            self.enqueue(
                Demand {
                    predicate: p,
                    subject: Some(v),
                    object: None,
                },
                limits,
            )?;
            self.enqueue(
                Demand {
                    predicate: p,
                    subject: None,
                    object: Some(v),
                },
                limits,
            )?;
        }
        Ok(())
    }
    fn expand(&mut self, target: Demand, limits: &mut Limits) -> Result<()> {
        let subjects = members(target.subject, &self.equal, limits)?;
        let objects = members(target.object, &self.equal, limits)?;
        for s in subjects {
            for &o in &objects {
                limits.charge(1, 0)?;
                let d = Demand {
                    subject: s,
                    object: o,
                    ..target
                };
                if d != target && self.aliases.entry(d).or_default().insert(target) {
                    self.enqueue(d, limits)?;
                    for t in self.answers.get(&d).cloned().unwrap_or_default() {
                        self.alias_answer(target, t, limits)?;
                    }
                }
            }
        }
        Ok(())
    }
    fn observe(&mut self, t: Triple, limits: &mut Limits) -> Result<()> {
        if !self.observed.insert(t) {
            return Ok(());
        }
        limits.charge(1, 128)?;
        let s = EncodedValue::node(t.subject);
        if self.program.functional_predicates().contains(&t.predicate)
            || (self.program.conflict_type_predicate() == t.predicate
                && !self.program.disjoint_classes().is_empty())
        {
            self.need(
                Demand {
                    predicate: t.predicate,
                    subject: Some(s),
                    object: None,
                },
                limits,
            )?;
            if self.program.functional_predicates().contains(&t.predicate) {
                self.equality(t.object, limits)?;
            }
        }
        if Some(t.predicate) == self.program.same_as()
            && node(t.object).is_some()
            && self.equal.entry(s).or_default().insert(t.object)
        {
            self.equal.entry(t.object).or_default().insert(s);
            self.equality(s, limits)?;
            self.equality(t.object, limits)?;
            if self.changed_members.contains(&s) || self.changed_members.contains(&t.object) {
                for v in members(Some(s), &self.equal, limits)?.into_iter().flatten() {
                    self.equality_impact(v, limits)?;
                }
            }
            for demand in self.primary.clone() {
                self.expand(demand, limits)?;
            }
        }
        Ok(())
    }
    async fn open(
        &mut self,
        d: Demand,
        inputs: &mut Inputs<'_>,
        limits: &mut Limits,
    ) -> Result<()> {
        for physical in self.program.magic_preimages(d, || limits.charge(1, 128))? {
            for &t in inputs.probe(physical, limits).await? {
                self.emit(Some(d), t, limits)?;
            }
            for (ri, rule) in self.program.rules().iter().enumerate() {
                limits.charge(1, 0)?;
                if rule.head.predicate != physical.predicate {
                    continue;
                }
                let mut env = Bindings::new();
                if bind(rule.head.subject, physical.subject, &mut env)
                    && bind(rule.head.object, physical.object, &mut env)
                {
                    self.suffix(
                        Suffix {
                            result: Some(d),
                            rule: ri,
                            todo: (0..rule.body.len()).collect(),
                            env,
                        },
                        limits,
                    )?;
                }
            }
        }
        Ok(())
    }
    fn resume(&mut self, w: &Waiter, t: Triple, limits: &mut Limits) -> Result<()> {
        limits.charge(1, 0)?;
        let mut next = w.suffix.clone();
        if bind(
            w.atom.subject,
            Some(EncodedValue::node(t.subject)),
            &mut next.env,
        ) && bind(w.atom.object, Some(t.object), &mut next.env)
        {
            self.suffix(next, limits)?;
        }
        Ok(())
    }
    fn advance(&mut self, mut suffix: Suffix, limits: &mut Limits) -> Result<()> {
        let rule = &self.program.rules()[suffix.rule];
        let step = rule.body.len() - suffix.todo.len();
        if step > limits.budget.max_depth {
            return Err(limits.exceeded("join depth", limits.budget.max_depth));
        }
        // Choose the most-bound remaining atom. On a tie preserve source order.
        let selected = suffix
            .todo
            .iter()
            .enumerate()
            .map(|(slot, &i)| {
                let d = pattern(rule.body[i], &suffix.env);
                (
                    (
                        usize::from(d.subject.is_some()) + usize::from(d.object.is_some()),
                        std::cmp::Reverse(slot),
                    ),
                    d,
                )
            })
            .max_by_key(|(rank, _)| *rank);
        if let Some(((_, std::cmp::Reverse(slot)), next)) = selected {
            if next.subject.is_some_and(|v| node(v).is_none()) {
                return Ok(());
            }
            self.need(next, limits)?;
            let atom = rule.body[suffix.todo.remove(slot)];
            let waiter = Waiter { suffix, atom };
            limits.charge(
                1,
                256 + waiter.suffix.env.len() * 96 + waiter.suffix.todo.len() * size_of::<usize>(),
            )?;
            if self.waiting.entry(next).or_default().insert(waiter.clone()) {
                let ready = self.answers.get(&next).cloned().unwrap_or_default();
                for t in ready {
                    self.resume(&waiter, t, limits)?;
                }
            }
        } else {
            let head = pattern(rule.head, &suffix.env);
            if let (Some(s), Some(object)) = (head.subject.and_then(node), head.object) {
                self.emit(
                    suffix.result,
                    Triple {
                        subject: s,
                        predicate: head.predicate,
                        object,
                    },
                    limits,
                )?;
            }
        }
        Ok(())
    }
}

pub(super) async fn discover(
    program: &Program,
    goal: Demand,
    inputs: &mut Inputs<'_>,
    limits: &mut Limits,
) -> Result<()> {
    let mut constraint_rules = BTreeSet::new();
    let mut needed = Vec::from_iter(program.functional_predicates().iter().copied());
    if !program.disjoint_classes().is_empty() {
        needed.push(program.conflict_type_predicate());
    }
    let mut visited = BTreeSet::new();
    while let Some(p) = needed.pop() {
        if !visited.insert(p) {
            continue;
        }
        let physical = program.source_predicates(p);
        for (ri, rule) in program.rules().iter().enumerate() {
            limits.charge(1, 0)?;
            if physical.contains(rule.head.predicate.get()) && constraint_rules.insert(ri) {
                needed.extend(rule.body.iter().map(|a| a.predicate));
            }
        }
    }
    let mut m = Magic {
        program,
        demands: BTreeSet::new(),
        suffixes: BTreeSet::new(),
        answers: BTreeMap::new(),
        waiting: BTreeMap::new(),
        queue: VecDeque::new(),
        observed: BTreeSet::new(),
        equal: BTreeMap::new(),
        primary: BTreeSet::new(),
        aliases: BTreeMap::new(),
        constraint_rules,
        impacted: BTreeSet::new(),
        incident: BTreeSet::new(),
        changed_members: BTreeSet::new(),
    };
    m.need(goal, limits)?;
    for edit in inputs.edited() {
        let subject = Some(EncodedValue::node(edit.subject));
        if program.has_constraints() {
            m.emit(None, edit, limits)?;
        }
        m.need(
            Demand {
                subject,
                predicate: edit.predicate,
                object: Some(edit.object),
            },
            limits,
        )?;
    }
    let mut round = 0_u32;
    while let Some(event) = m.queue.pop_front() {
        limits.charge(1, 0)?;
        if round.is_multiple_of(64) {
            let mut yielded = false;
            poll_fn(|cx| {
                if yielded {
                    Poll::Ready(())
                } else {
                    yielded = true;
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
            })
            .await;
        }
        round = round.wrapping_add(1);
        match event {
            Event::Need(d) => m.open(d, inputs, limits).await?,
            Event::Bind(s) => m.advance(s, limits)?,
            Event::Impact(t) => m.propagate(t, limits)?,
            Event::Answer(d, t) => {
                if m.incident.contains(&d) {
                    m.emit(None, t, limits)?;
                }
                for target in m.aliases.get(&d).cloned().unwrap_or_default() {
                    m.alias_answer(target, t, limits)?;
                }
                for w in m.waiting.get(&d).cloned().unwrap_or_default() {
                    m.resume(&w, t, limits)?;
                }
            }
        }
    }
    Ok(())
}
type Links = BTreeMap<EncodedValue, BTreeSet<EncodedValue>>;
fn members(
    start: Option<EncodedValue>,
    links: &Links,
    limits: &mut Limits,
) -> Result<BTreeSet<Option<EncodedValue>>> {
    let mut out = BTreeSet::from([start]);
    let mut stack = start.into_iter().collect::<Vec<_>>();
    while let Some(v) = stack.pop() {
        limits.charge(1, 0)?;
        for &next in links.get(&v).into_iter().flatten() {
            limits.charge(1, 0)?;
            if out.insert(Some(next)) {
                stack.push(next);
            }
        }
    }
    Ok(out)
}
pub(super) fn project(
    goal: Demand,
    equality: Option<PredId>,
    facts: &BTreeSet<Triple>,
    limits: &mut Limits,
) -> Result<BTreeSet<Triple>> {
    let mut links = Links::new();
    for t in facts {
        limits.charge(1, 0)?;
        if Some(t.predicate) == equality && node(t.object).is_some() {
            let s = EncodedValue::node(t.subject);
            limits.charge(1, 192)?;
            links.entry(s).or_default().insert(t.object);
            links.entry(t.object).or_default().insert(s);
        }
    }
    let subjects = members(goal.subject, &links, limits)?;
    let objects = members(goal.object, &links, limits)?;
    let mut out = BTreeSet::new();
    for &t in facts {
        if t.predicate == goal.predicate
            && (goal.subject.is_none() || subjects.contains(&Some(EncodedValue::node(t.subject))))
            && (goal.object.is_none() || objects.contains(&Some(t.object)))
        {
            out.insert(Triple {
                subject: goal.subject.and_then(node).unwrap_or(t.subject),
                object: goal.object.unwrap_or(t.object),
                ..t
            });
        }
    }
    Ok(out)
}
