//! Schema-pinned L1 rewrites and a compiled, range-restricted positive Horn program.
mod l1;
mod query;
mod schedule;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use ontobase_metamodel::{CompiledOntology, HierarchyBudget, OntologyDefinition};
use ontobase_traits::{ConceptId, EncodedValue, NodeId, PredId, RoaringBitmap, SchemaEpoch};
pub use query::{L1Match, L1Query, L1QueryBudget};
use thiserror::Error;

/// A logical tuple. Namespace, provenance, transaction time and business time
/// belong to each supporting assertion rather than to its pattern variables.
pub use ontobase_traits::ReasoningTriple as Triple;
pub use ontobase_traits::RuleWeight;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Term {
    Var(u8),
    Const(EncodedValue),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Atom {
    pub subject: Term,
    pub predicate: PredId,
    pub object: Term,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Rule {
    pub id: String,
    pub head: Atom,
    pub body: Vec<Atom>,
}

#[derive(Debug)]
pub struct Stratum {
    pub recursive: bool,
    /// Indices into the immutable rule directory, in deterministic order.
    pub rules: Vec<usize>,
}

#[derive(Debug, Error)]
pub enum ProgramError {
    #[error("invalid rule program: {0}")]
    Invalid(String),
    #[error("rule compiler exceeded {0} budget")]
    Budget(&'static str),
}

struct Fuel(usize);

impl Fuel {
    fn charge(&mut self, count: usize) -> Result<(), ProgramError> {
        self.0 = self
            .0
            .checked_sub(count)
            .ok_or(ProgramError::Budget("work"))?;
        Ok(())
    }
}

pub struct Program {
    schema: SchemaEpoch,
    ontology_hash: blake3::Hash,
    default_ontology: bool,
    unweighted_fingerprint: [u8; 32],
    fingerprint: [u8; 32],
    weights: BTreeMap<usize, RuleWeight>,
    l1: l1::Rewrites,
    rules: Vec<Rule>,
    strata: Vec<Stratum>,
    subscriptions: BTreeMap<PredId, Vec<(usize, usize)>>,
}

impl Program {
    pub fn compile(
        ontology: &CompiledOntology,
        mut rules: Vec<Rule>,
        budget: HierarchyBudget,
    ) -> Result<Self, ProgramError> {
        let mut fuel = Fuel(budget.max_work);
        let model = ontology.definition();
        let l1 = l1::Rewrites::build(ontology, budget.max_nodes, &mut fuel)?;
        let linked = |predicate, a, b| Atom {
            predicate: PredId::new(predicate),
            subject: Term::Var(a),
            object: Term::Var(b),
        };
        for &predicate in &model.rbox.symmetric {
            rules.push(Rule {
                id: format!("owl:symmetric:{predicate}"),
                head: linked(predicate, 1, 0),
                body: vec![linked(predicate, 0, 1)],
            });
        }
        for &predicate in &model.rbox.transitive {
            rules.push(Rule {
                id: format!("owl:transitive:{predicate}"),
                head: linked(predicate, 0, 2),
                body: vec![linked(predicate, 0, 1), linked(predicate, 1, 2)],
            });
        }
        for (&head, chains) in &model.rbox.chains {
            for (index, chain) in chains.iter().enumerate() {
                let last = u8::try_from(chain.len())
                    .map_err(|_| ProgramError::Budget("chain variables"))?;
                fuel.charge(chain.len())?;
                rules.push(Rule {
                    id: format!("owl:chain:{head}:{index}"),
                    head: linked(head, 0, last),
                    body: chain
                        .iter()
                        .zip(0..last)
                        .map(|(&p, i)| linked(p, i, i + 1))
                        .collect(),
                });
            }
        }
        if rules.len() > budget.max_nodes {
            return Err(ProgramError::Budget("rules"));
        }
        rules.sort_by(|a, b| a.id.cmp(&b.id));
        if rules.windows(2).any(|w| w[0].id == w[1].id) {
            return Err(ProgramError::Invalid("duplicate rule ID".into()));
        }
        let mut subscriptions: BTreeMap<PredId, Vec<(usize, usize)>> = BTreeMap::new();
        for (index, rule) in rules.iter().enumerate() {
            fuel.charge(rule.body.len().saturating_add(1))?;
            if rule.id.is_empty() || rule.body.is_empty() {
                return Err(ProgramError::Invalid(
                    "rule ID and body must be nonempty".into(),
                ));
            }
            if rule.body.len() > 128 {
                return Err(ProgramError::Budget("rule body length"));
            }
            let mut bound = [false; 256];
            for (pos, atom) in rule.body.iter().enumerate() {
                validate_atom(*atom, ontology)?;
                for term in [atom.subject, atom.object] {
                    if let Term::Var(v) = term {
                        bound[usize::from(v)] = true;
                    }
                }
                for physical in l1.sources(atom.predicate) {
                    fuel.charge(1)?;
                    subscriptions
                        .entry(PredId::new(physical))
                        .or_default()
                        .push((index, pos));
                }
            }
            validate_atom(rule.head, ontology)?;
            for term in [rule.head.subject, rule.head.object] {
                if let Term::Var(v) = term
                    && !bound[usize::from(v)]
                {
                    return Err(ProgramError::Invalid(format!(
                        "unbound head variable in {}",
                        rule.id
                    )));
                }
            }
        }
        let strata = schedule::schedule(&rules, &subscriptions, budget.max_edges, &mut fuel)?;
        let mut digest = blake3::Hasher::new();
        digest.update(b"OntoBase/S5/positive-horn/v1");
        let model_bytes = model
            .to_bytes()
            .map_err(|e| ProgramError::Invalid(e.to_string()))?;
        let default_ontology = model.epoch == 0
            && model_bytes
                == OntologyDefinition::default()
                    .to_bytes()
                    .map_err(|e| ProgramError::Invalid(e.to_string()))?;
        digest.update(&(model_bytes.len() as u64).to_be_bytes());
        digest.update(&model_bytes);
        for rule in &rules {
            digest.update(&(rule.id.len() as u64).to_be_bytes());
            digest.update(rule.id.as_bytes());
            digest.update(&(rule.body.len() as u64).to_be_bytes());
            for atom in std::iter::once(&rule.head).chain(&rule.body) {
                digest.update(&atom.predicate.to_be_bytes());
                for term in [atom.subject, atom.object] {
                    match term {
                        Term::Var(v) => digest.update(&[0, v]),
                        Term::Const(c) => {
                            digest.update(&[1, c.as_bytes().len() as u8]);
                            digest.update(c.as_bytes())
                        }
                    };
                }
            }
        }
        let fingerprint = *digest.finalize().as_bytes();
        Ok(Self {
            schema: SchemaEpoch(model.epoch),
            ontology_hash: blake3::hash(&model_bytes),
            default_ontology,
            unweighted_fingerprint: fingerprint,
            fingerprint,
            weights: BTreeMap::new(),
            l1,
            rules,
            strata,
            subscriptions,
        })
    }

    /// Replace all rule factors. Identity is encoded by absence, maintaining
    /// the Sprint 5 fingerprint for every originally unweighted program.
    pub fn with_rule_weights(
        mut self,
        weights: BTreeMap<String, RuleWeight>,
    ) -> Result<Self, ProgramError> {
        self.weights.clear();
        let mut digest = blake3::Hasher::new();
        digest.update(b"OntoBase/rule-weights/v1");
        digest.update(&self.unweighted_fingerprint);
        for (id, weight) in weights {
            let index = self
                .rules
                .binary_search_by(|r| r.id.cmp(&id))
                .map_err(|_| ProgramError::Invalid(format!("unknown weighted rule {id}")))?;
            if weight != RuleWeight::default() {
                digest.update(&(index as u64).to_be_bytes());
                digest.update(&weight.confidence.to_bits().to_be_bytes());
                digest.update(&weight.cost.to_be_bytes());
                self.weights.insert(index, weight);
            }
        }
        self.fingerprint = if self.weights.is_empty() {
            self.unweighted_fingerprint
        } else {
            *digest.finalize().as_bytes()
        };
        Ok(self)
    }

    pub(crate) fn weight(&self, index: usize) -> RuleWeight {
        self.weights.get(&index).copied().unwrap_or_default()
    }

    pub fn schema(&self) -> SchemaEpoch {
        self.schema
    }
    pub fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }
    pub fn strata(&self) -> &[Stratum] {
        &self.strata
    }
    /// RBox body positions potentially affected by this physical predicate,
    /// including inverse, hierarchy, domain and range triggers.
    pub fn subscriptions(&self, source: PredId) -> &[(usize, usize)] {
        self.subscriptions.get(&source).map_or(&[], Vec::as_slice)
    }
    pub fn source_predicates(&self, logical: PredId) -> RoaringBitmap {
        self.l1.sources(logical)
    }
    pub fn class_ordinal(&self, id: ConceptId) -> Option<u32> {
        self.l1.ordinal(id)
    }
    pub fn ordinal_class(&self, ordinal: u32) -> Option<ConceptId> {
        self.l1.class(ordinal)
    }
    pub fn class_descendants(&self, id: ConceptId) -> Option<&RoaringBitmap> {
        self.l1.descendants(id)
    }
    /// The input is itself a valid match. Alternate hierarchy paths over
    /// the same source yield the same logical match exactly once.
    pub fn rewrite(&self, fact: &Triple) -> BTreeSet<Triple> {
        self.try_rewrite(fact, || Ok::<_, std::convert::Infallible>(()))
            .unwrap_or_else(|never| match never {})
    }

    /// Charge each candidate before inserting it in the transient result or
    /// extending the frontier. A request can stop midway through a large TBox.
    pub fn try_rewrite<E>(
        &self,
        fact: &Triple,
        visit: impl FnMut() -> Result<(), E>,
    ) -> Result<BTreeSet<Triple>, E> {
        self.l1.expand(*fact, visit)
    }
}

fn object_node(value: EncodedValue) -> Option<NodeId> {
    NodeId::from_be_bytes(value.as_bytes().try_into().ok()?).ok()
}

fn validate_atom(atom: Atom, model: &CompiledOntology) -> Result<(), ProgramError> {
    let definition = model.definition();
    let p = atom.predicate.get();
    if p != definition.abox.type_predicate && !definition.tbox.predicates.contains_key(&p) {
        return Err(ProgramError::Invalid(format!("undeclared predicate {p}")));
    }
    if let Term::Const(c) = atom.subject
        && object_node(c).is_none()
    {
        return Err(ProgramError::Invalid(
            "a literal cannot be a subject".into(),
        ));
    }
    Ok(())
}
