use super::*;
use ontobase_traits::{TimestampNs, TrustTier, ValidInterval};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, btree_map::Entry},
    time::Instant,
};

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Proof {
    witnesses: BTreeSet<super::super::Witness>,
    trust: TrustTier,
}
impl Default for Proof {
    fn default() -> Self {
        Self {
            witnesses: BTreeSet::new(),
            trust: TrustTier::SystemVerified,
        }
    }
}
impl Proof {
    fn include_stored(&mut self, rhs: &index::Stored, m: &mut Meter) -> Result<()> {
        m.work(rhs.witnesses.len() + 1)?;
        m.allocate(rhs.witnesses.len().saturating_mul(128))?;
        self.trust = self.trust.combine(rhs.trust);
        self.witnesses.extend(rhs.witnesses.iter().cloned());
        Ok(())
    }

    fn include(&mut self, rhs: &Self, m: &mut Meter) -> Result<()> {
        m.work(rhs.witnesses.len() + 1)?;
        m.allocate(rhs.witnesses.len().saturating_mul(128))?;
        self.trust = self.trust.combine(rhs.trust);
        self.witnesses.extend(rhs.witnesses.iter().cloned());
        Ok(())
    }
}
#[derive(Clone, Default)]
struct Row {
    bindings: Bindings,
    proof: Proof,
}
impl Row {
    fn bind(&mut self, s: &Slot, t: &Term) -> bool {
        match s {
            Slot::Constant(k) => k == t,
            Slot::Var(k) => match self.bindings.entry(k.clone()) {
                Entry::Occupied(v) => v.get() == t,
                Entry::Vacant(v) => {
                    v.insert(t.clone());
                    true
                }
            },
        }
    }
    fn get<'a>(&'a self, slot: &'a Slot) -> Option<&'a Term> {
        match slot {
            Slot::Constant(t) => Some(t),
            Slot::Var(k) => self.bindings.get(k),
        }
    }
    fn bytes(&self) -> usize {
        self.bindings
            .iter()
            .map(|(k, v)| k.len() + term_size(v) + 112)
            .sum::<usize>()
            .saturating_add(128 + self.proof.witnesses.len() * 128)
    }
}
fn term_size(t: &Term) -> usize {
    match t {
        Term::Iri(s) | Term::Blank(s) => s.len(),
        Term::Literal { lexical, datatype } => lexical.len() + datatype.len(),
    }
}
struct Meter {
    visits: usize,
    probes: usize,
    bytes: usize,
    rows: usize,
    regex: usize,
    deadline: Instant,
}
impl Meter {
    fn probe(&mut self) -> Result<()> {
        self.probes = self
            .probes
            .checked_sub(1)
            .ok_or_else(|| Diagnostic::execution("BudgetExceeded", "graph probes"))?;
        self.work(1)
    }
    fn work(&mut self, n: usize) -> Result<()> {
        self.visits = self
            .visits
            .checked_sub(n)
            .ok_or_else(|| Diagnostic::execution("BudgetExceeded", "work"))?;
        if Instant::now() >= self.deadline {
            return Err(Diagnostic::execution("Timeout", "query deadline"));
        }
        Ok(())
    }
    fn allocate(&mut self, n: usize) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_sub(n)
            .ok_or_else(|| Diagnostic::execution("BudgetExceeded", "bytes"))?;
        Ok(())
    }
    fn push(&mut self, rows: &mut Vec<Row>, row: Row) -> Result<()> {
        if rows.len() >= self.rows {
            return Err(Diagnostic::execution("BudgetExceeded", "intermediate rows"));
        }
        self.work(1)?;
        self.allocate(row.bytes())?;
        rows.push(row);
        Ok(())
    }
}
mod index;
pub(crate) use index::IndexedRdfGraph;
type Triples = IndexedRdfGraph;

impl Group {
    fn scope(&self, mut supplied: BTreeSet<String>) -> Result<BTreeSet<String>> {
        for op in &self.ops {
            match op {
                Operation::Pattern(p) => {
                    for slot in p.slots() {
                        if let Slot::Var(name) = slot {
                            supplied.insert(name.clone());
                        }
                    }
                }
                Operation::Optional(g) => {
                    if !g.references(&supplied) {
                        return Err(Diagnostic::execution(
                            "UnsupportedFeature",
                            "OPTIONAL requires a shared bound variable",
                        ));
                    }
                    g.scope(supplied.clone())?;
                }
                Operation::Alternatives(arms) => {
                    let mut common: Option<BTreeSet<String>> = None;
                    for g in arms {
                        let next = g.scope(supplied.clone())?;
                        common = Some(match common {
                            None => next,
                            Some(prev) => prev.intersection(&next).cloned().collect(),
                        });
                    }
                    if let Some(common) = common {
                        supplied = common;
                    }
                }
            }
        }
        Ok(supplied)
    }
    fn references(&self, n: &BTreeSet<String>) -> bool {
        self.ops.iter().any(|op| match op {
            Operation::Pattern(p) => p
                .slots()
                .into_iter()
                .any(|s| matches!(s,Slot::Var(k) if n.contains(k))),
            Operation::Alternatives(gs) => gs.iter().any(|g| g.references(n)),
            Operation::Optional(g) => g.references(n),
        })
    }
}
impl Pattern {
    fn slots(&self) -> Vec<&Slot> {
        let first = match &self.p {
            Path::Edge(s) | Path::Sequence(s, _) | Path::Repeat(s, _, _) => s,
        };
        vec![&self.s, &first.pred, &self.o]
    }
}
fn edge(
    graph: &Triples,
    step: &Step,
    s: &Slot,
    o: &Slot,
    row: &Row,
    m: &mut Meter,
) -> Result<Vec<Row>> {
    m.probe()?;
    let mut result = Vec::new();
    let (start, end) = if step.inverse { (o, s) } else { (s, o) };
    let pred = match row.get(&step.pred) {
        Some(Term::Iri(i)) => Some(i.as_str()),
        Some(_) => {
            m.work(graph.spo.len())?;
            return Ok(result);
        }
        None => None,
    };
    let hits = graph.lookup(row.get(start), pred, row.get(end));
    graph.scan(hits.iter().copied(), m, |t, p, m| {
        let (a, b) = if step.inverse {
            (&t.object, &t.subject)
        } else {
            (&t.subject, &t.object)
        };
        if row.get(s).is_some_and(|x| x != a)
            || row.get(o).is_some_and(|x| x != b)
            || row
                .get(&step.pred)
                .is_some_and(|x| !matches!(x,Term::Iri(k) if *k==t.predicate))
        {
            return Ok(());
        }
        let mut r = row.clone();
        if r.bind(s, a) && r.bind(o, b) && r.bind(&step.pred, &Term::Iri(t.predicate.clone())) {
            r.proof.include_stored(p, m)?;
            m.push(&mut result, r)?;
        }
        Ok(())
    })?;
    Ok(result)
}
fn expand(p: &Pattern, graph: &Triples, row: &Row, m: &mut Meter) -> Result<Vec<Row>> {
    match &p.p {
        Path::Edge(step) => {
            if step.inverse && row.get(&p.s).is_none() && row.get(&p.o).is_none() {
                return Err(Diagnostic::execution(
                    "UnsupportedFeature",
                    "inverse path requires a bound endpoint",
                ));
            }
            edge(graph, step, &p.s, &p.o, row, m)
        }
        Path::Sequence(a, b) => {
            let mid = Slot::Var("\0path".into());
            let mut out = Vec::new();
            if row.get(&p.s).is_none() && row.get(&p.o).is_none() {
                return Err(Diagnostic::execution(
                    "UnsupportedFeature",
                    "path requires a bound endpoint",
                ));
            }
            for first in edge(graph, a, &p.s, &mid, row, m)? {
                for mut r in edge(graph, b, &mid, &p.o, &first, m)? {
                    r.bindings.remove("\0path");
                    m.push(&mut out, r)?;
                }
            }
            Ok(out)
        }
        Path::Repeat(step, min, max) => {
            let (from, to, reverse) = if row.get(&p.s).is_some() {
                (&p.s, &p.o, false)
            } else {
                (&p.o, &p.s, true)
            };
            let Some(anchor) = row.get(from) else {
                return Err(Diagnostic::execution(
                    "UnsupportedFeature",
                    "path requires a bound endpoint",
                ));
            };
            let mut anchor_proof = Proof::default();
            m.probe()?;
            let mut seen = false;
            let incident = graph
                .lookup(Some(anchor), None, None)
                .iter()
                .chain(graph.lookup(None, None, Some(anchor)))
                .copied()
                .collect::<BTreeSet<_>>();
            graph.scan(incident, m, |_, proof, m| {
                anchor_proof.include_stored(proof, m)?;
                seen = true;
                Ok(())
            })?;
            if !seen {
                return Ok(Vec::new());
            }
            let mut wave = BTreeMap::from([(anchor.clone(), Proof::default())]);
            let mut endpoints = BTreeMap::new();
            if *min == 0 {
                endpoints.insert(anchor.clone(), anchor_proof);
            }
            for depth in 1..=*max {
                m.probe()?;
                let mut next: BTreeMap<Term, Proof> = BTreeMap::new();
                let mut ranks = Vec::new();
                if let Slot::Constant(Term::Iri(pred)) = &step.pred {
                    for key in wave.keys() {
                        let hits = if step.inverse ^ reverse {
                            graph.lookup(None, Some(pred), Some(key))
                        } else {
                            graph.lookup(Some(key), Some(pred), None)
                        };
                        ranks.extend_from_slice(hits);
                    }
                }
                ranks.sort_unstable();
                graph.scan(ranks, m, |t, proof, m| {
                    let (a, b) = if step.inverse ^ reverse {
                        (&t.object, &t.subject)
                    } else {
                        (&t.subject, &t.object)
                    };
                    if let Some(old) = wave.get(a) {
                        m.allocate(128 + term_size(b))?;
                        let path = next.entry(b.clone()).or_default();
                        path.include(old, m)?;
                        path.include_stored(proof, m)?;
                    }
                    Ok(())
                })?;
                if depth >= *min {
                    for (t, w) in &next {
                        endpoints.entry(t.clone()).or_default().include(w, m)?;
                    }
                }
                if next.is_empty() {
                    break;
                }
                wave = next;
            }
            let mut out = Vec::new();
            for (t, proof) in endpoints {
                let mut r = row.clone();
                if r.bind(to, &t) {
                    r.proof.include(&proof, m)?;
                    m.push(&mut out, r)?;
                }
            }
            Ok(out)
        }
    }
}
fn solve(g: &Group, graph: &Triples, seed: Row, m: &mut Meter) -> Result<Vec<Row>> {
    m.work(1)?;
    let mut rows = vec![seed];
    for op in &g.ops {
        let mut next = Vec::new();
        for row in rows {
            match op {
                Operation::Pattern(p) => {
                    for r in expand(p, graph, &row, m)? {
                        m.push(&mut next, r)?;
                    }
                }
                Operation::Alternatives(arms) => {
                    for group in arms {
                        for r in solve(group, graph, row.clone(), m)? {
                            m.push(&mut next, r)?;
                        }
                    }
                }
                Operation::Optional(group) => {
                    let matched = solve(group, graph, row.clone(), m)?;
                    if matched.is_empty() {
                        m.push(&mut next, row)?;
                    } else {
                        for r in matched {
                            m.push(&mut next, r)?;
                        }
                    }
                }
            }
        }
        rows = next;
    }
    let mut filtered = Vec::new();
    for row in rows {
        let mut keep = true;
        for expr in &g.filters {
            if expr.truth(&row, m)? != Some(true) {
                keep = false;
                break;
            }
        }
        if keep {
            filtered.push(row);
        }
    }
    Ok(filtered)
}
mod filter;
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
enum Answer {
    Binding(usize, Bindings),
    Triple(crate::rdf::Triple),
    Ask,
}
fn instant(query: &Query, graph: &Triples, m: &mut Meter) -> Result<BTreeMap<(Answer, Proof), ()>> {
    let mut solutions = solve(&query.body, graph, Row::default(), m)?;
    let n = solutions.len();
    m.work(n.saturating_mul(n.checked_ilog2().unwrap_or(0) as usize + 1))?;
    solutions.sort_by(|a, b| {
        for (key, desc) in &query.order {
            let cmp = filter::order(a.bindings.get(key), b.bindings.get(key));
            if !cmp.is_eq() {
                return if *desc { cmp.reverse() } else { cmp };
            }
        }
        a.bindings.cmp(&b.bindings)
    });
    let mut out = BTreeMap::new();
    match &query.form {
        Form::Ask => {
            if !solutions.is_empty() {
                let mut proof = Proof::default();
                for row in solutions {
                    proof.include(&row.proof, m)?;
                }
                out.insert((Answer::Ask, proof), ());
            }
        }
        Form::Select { fields, distinct } => {
            let mut merged = Vec::<(Bindings, Proof)>::new();
            let mut index = BTreeMap::<Bindings, usize>::new();
            for row in solutions {
                let mut v = row.bindings;
                v.retain(|k, _| {
                    !k.starts_with('\0') && fields.as_ref().is_none_or(|cols| cols.contains(k))
                });
                if *distinct {
                    match index.entry(v.clone()) {
                        Entry::Occupied(i) => {
                            merged[*i.get()].1.include(&row.proof, m)?;
                            continue;
                        }
                        Entry::Vacant(i) => {
                            i.insert(merged.len());
                        }
                    }
                }
                merged.push((v, row.proof));
            }
            for (rank, (v, proof)) in merged
                .into_iter()
                .skip(query.offset)
                .take(query.limit.unwrap_or(usize::MAX))
                .enumerate()
            {
                out.insert((Answer::Binding(rank, v), proof), ());
            }
        }
        Form::Construct(templates) => {
            let mut projected: BTreeMap<crate::rdf::Triple, Proof> = BTreeMap::new();
            for row in solutions
                .into_iter()
                .skip(query.offset)
                .take(query.limit.unwrap_or(usize::MAX))
            {
                for p in templates {
                    m.work(1)?;
                    let Path::Edge(step) = &p.p else { continue };
                    let (Some(s), Some(Term::Iri(k)), Some(o)) =
                        (row.get(&p.s), row.get(&step.pred), row.get(&p.o))
                    else {
                        continue;
                    };
                    if matches!(s, Term::Literal { .. }) {
                        continue;
                    }
                    let t = crate::rdf::Triple {
                        subject: s.clone(),
                        predicate: k.clone(),
                        object: o.clone(),
                    };
                    m.probe()?;
                    if let Some(actual) = graph.get(&t) {
                        let proof = projected.entry(t).or_default();
                        proof.include_stored(actual, m)?;
                        proof.include(&row.proof, m)?;
                    }
                }
            }
            for (triple, proof) in projected {
                out.insert((Answer::Triple(triple), proof), ());
            }
        }
    }
    Ok(out)
}
#[cfg(test)]
pub(crate) fn evaluate(
    query: &Query,
    facts: &[Visible],
    point: Option<TimestampNs>,
    options: ontobase_query::join::JoinOptions,
) -> Result<Value> {
    evaluate_indexed(query, facts, point, options, &mut None)
}
/// Retain only a complete point slice. A history query holds at most one
/// active slice and always uses the same authorized interval boundaries.
pub(crate) fn evaluate_indexed(
    query: &Query,
    facts: &[Visible],
    point: Option<TimestampNs>,
    options: ontobase_query::join::JoinOptions,
    cached: &mut Option<std::sync::Arc<IndexedRdfGraph>>,
) -> Result<Value> {
    let mut m = Meter {
        visits: options.max_visits,
        probes: options.max_probes,
        bytes: options.max_bytes,
        rows: options.max_rows,
        regex: 8_388_608,
        deadline: Instant::now()
            .checked_add(options.timeout)
            .ok_or_else(|| Diagnostic::execution("BudgetExceeded", "timeout"))?,
    };
    query.body.scope(BTreeSet::new())?;
    let initial = (m.visits, m.bytes);
    let frame = point.map_or(ValidInterval::ALL, ValidInterval::at);
    let mut cuts = BTreeSet::from([frame.start()]);
    for f in facts {
        m.work(1)?;
        if let Some(i) = f.interval.intersection(frame) {
            m.allocate(64)?;
            cuts.insert(i.start());
            if let Some(t) = i.end() {
                cuts.insert(t);
            }
        }
    }
    let mut cuts = cuts.into_iter().peekable();
    let mut previous: BTreeMap<(Answer, Proof), usize> = BTreeMap::new();
    let mut runs: Vec<(Answer, Proof, TimestampNs, Option<TimestampNs>)> = Vec::new();
    while let Some(t) = cuts.next() {
        if !frame.contains(t) {
            continue;
        }
        let end = cuts.peek().copied().or(frame.end());
        let graph = if let Some(graph) = cached.as_ref() {
            // A point cache is admitted only after this identical budget has
            // successfully paid both the interval cut and input witness scan.
            m.work(graph.visits)?;
            m.allocate(graph.bytes)?;
            graph.clone()
        } else {
            let mut graph = BTreeMap::<crate::rdf::Triple, Proof>::new();
            for f in facts {
                m.work(1)?;
                if !f.interval.contains(t) {
                    continue;
                }
                m.allocate(
                    128 + term_size(&f.triple.subject)
                        + f.triple.predicate.len()
                        + term_size(&f.triple.object)
                        + 128 * f.witnesses.len(),
                )?;
                let proof = graph.entry(f.triple.clone()).or_default();
                proof.witnesses.extend(f.witnesses.iter().cloned());
                proof.trust = proof.trust.combine(f.trust);
            }
            let graph = std::sync::Arc::new(Triples::new(
                graph,
                initial.0 - m.visits,
                initial.1 - m.bytes,
            ));
            if point.is_some() {
                *cached = Some(graph.clone());
            }
            graph
        };
        let mut next = BTreeMap::new();
        for (key, ()) in instant(query, &graph, &mut m)? {
            let i = if let Some(i) = previous.remove(&key) {
                runs[i].3 = end;
                i
            } else {
                if runs.len() >= m.rows {
                    return Err(Diagnostic::execution("BudgetExceeded", "result rows"));
                }
                m.allocate(256 + 128 * key.1.witnesses.len())?;
                runs.push((key.0.clone(), key.1.clone(), t, end));
                runs.len() - 1
            };
            next.insert(key, i);
        }
        previous = next;
    }
    let any = !runs.is_empty();
    let mut ask_intervals = Vec::new();
    let mut rows = Vec::new();
    for (answer, proof, start, end) in runs {
        let mut row = json!({"valid_start_ns":start.0.to_string(),"valid_end_ns":end.map(|t|t.0.to_string()),"trust":match proof.trust{TrustTier::ExternalUntrusted=>"external_untrusted",TrustTier::UserDirect=>"user_direct",TrustTier::SystemVerified=>"system_verified"},"witnesses":proof.witnesses});
        match answer {
            Answer::Binding(rank, b) => {
                row["rank"] = json!(rank);
                row["bindings"] = json!(b);
            }
            Answer::Triple(t) => row["triple"] = json!(t),
            Answer::Ask => {
                ask_intervals.push(ValidInterval::new(start, end).map_err(|_| {
                    Diagnostic::execution("ExecutionError", "invalid answer interval")
                })?);
            }
        }
        rows.push(row);
    }
    Ok(match &query.form {
        Form::Select { fields, .. } => json!({"type":"select","fields":fields,"rows":rows}),
        Form::Ask => {
            let intervals=ValidInterval::union(ask_intervals).into_iter().map(|span|
                json!({"valid_start_ns":span.start().0.to_string(),"valid_end_ns":span.end().map(|t|t.0.to_string())})
            ).collect::<Vec<_>>();
            json!({"type":"ask","value":any,"intervals":intervals,"evidence":rows})
        }
        Form::Construct(_) => json!({"type":"construct","rows":rows}),
    })
}
