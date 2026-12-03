use crate::{LocalStorage, corrupt, invalid};
use ontobase_metamodel::OntologyDefinition;
use ontobase_traits::*;
use std::collections::BTreeSet;

impl LocalStorage {
    pub(super) fn bounded_model(
        &self,
        source: &BranchVersion,
        limit: usize,
    ) -> Result<Option<Bytes>> {
        let key = crate::manifest::schema_key(source.branch.tenant, source.schema);
        let Some(size) = self
            .models
            .size_of(key)
            .map_err(|e| crate::backend("size catalog model", e))?
        else {
            return Ok(None);
        };
        if size as usize > limit {
            return Err(Error::ReasoningBudget {
                epoch: source.head,
                stratum: None,
                rule: None,
                resource: "catalog model bytes",
                used: size as usize,
                limit,
            });
        }
        self.ontology_bytes(source.branch.tenant, source.schema)
    }
    pub(super) fn rule_difference(
        &self,
        left: &DiffSnapshot,
        right: &DiffSnapshot,
        budget: ReasoningBudget,
    ) -> Result<RuleDiff> {
        if left.version.branch.tenant != right.version.branch.tenant {
            return Err(Error::PermissionDenied);
        }
        let max = budget.max_candidates;
        let mut remaining = max;
        let started = std::time::Instant::now();
        let mut bytes = budget.max_bytes;
        let check_time = || {
            if started.elapsed() >= budget.timeout {
                Err(Error::Timeout {
                    operation: "catalog rule diff",
                    timeout: budget.timeout,
                })
            } else {
                Ok(())
            }
        };
        check_time()?;
        let mut collect = |side: &DiffSnapshot| -> Result<BTreeSet<RuleClause>> {
            let snap = self.pinned_version(&side.version)?;
            let checkpoint = self.read_entailed_checkpoint(&snap.branch, Some(snap.commit))?;
            let cp = checkpoint
                .filter(|p| p.epoch == snap.commit)
                .ok_or(Error::NotEntailed {
                    requested: snap.commit,
                    available: None,
                })?;
            if cp.schema != snap.schema || cp.rules != side.rules {
                return Err(invalid("rule fingerprint", "incompatible checkpoint"));
            }
            let definition = match self.bounded_model(&side.version, max.saturating_mul(1024))? {
                Some(raw) => {
                    bytes -= raw.len() * 16;
                    OntologyDefinition::from_bytes(&raw).map_err(|e| corrupt(e.to_string()))?
                }
                None if snap.schema.0 == 0 => OntologyDefinition::default(),
                None => {
                    return Err(Error::Unsupported {
                        operation: "recover catalog rules",
                    });
                }
            };
            let mut set = BTreeSet::new();
            let mut insert = |clause: RuleClause| -> Result<()> {
                let cost = match &clause {
                    RuleClause::Chain { body, .. } => body.len().saturating_add(1),
                    _ => 1,
                };
                check_time()?;
                let space = 2 * size_of::<RuleClause>() + 64 + cost.saturating_mul(8);
                bytes = bytes.checked_sub(space).ok_or(Error::ReasoningBudget {
                    epoch: snap.commit,
                    stratum: None,
                    rule: None,
                    resource: "rule diff bytes",
                    used: space,
                    limit: bytes,
                })?;
                remaining = remaining.checked_sub(cost).ok_or(Error::ReasoningBudget {
                    epoch: snap.commit,
                    stratum: None,
                    rule: None,
                    resource: "rule diff",
                    used: max.saturating_add(1),
                    limit: max,
                })?;
                set.insert(clause);
                Ok(())
            };
            use RuleClause as C;
            let pred = PredId::new;
            let concept = |v: u64| {
                ConceptId::from_be_bytes(v.to_be_bytes()).map_err(|e| corrupt(e.to_string()))
            };
            insert(C::TypePredicate(pred(definition.abox.type_predicate)))?;
            for (a, b) in definition.tbox.subclass {
                insert(C::Subclass(concept(a)?, concept(b)?))?;
            }
            for (a, b) in definition.tbox.equivalent_classes {
                insert(C::EquivalentClasses(concept(a.min(b))?, concept(a.max(b))?))?;
            }
            for (a, b) in definition.tbox.disjoint_classes {
                insert(C::DisjointClasses(concept(a.min(b))?, concept(a.max(b))?))?;
            }
            for (a, b) in definition.rbox.subproperty {
                insert(C::Subproperty(pred(a), pred(b)))?;
            }
            for (a, b) in definition.rbox.equivalent_properties {
                insert(C::EquivalentProperties(pred(a.min(b)), pred(a.max(b))))?;
            }
            for (a, b) in definition.rbox.inverses {
                insert(C::Inverse(pred(a.min(b)), pred(a.max(b))))?;
            }
            for p in definition.rbox.transitive {
                insert(C::Transitive(pred(p)))?;
            }
            for p in definition.rbox.symmetric {
                insert(C::Symmetric(pred(p)))?;
            }
            for p in definition.rbox.functional {
                insert(C::Functional(pred(p)))?;
            }
            if let Some(p) = definition.rbox.same_as {
                insert(C::SameAs(pred(p)))?;
            }
            for (p, prop) in definition.tbox.predicates {
                if let Some(c) = prop.domain {
                    insert(C::Domain(pred(p), concept(c)?))?;
                }
                if let Some(c) = prop.range {
                    insert(C::Range(pred(p), concept(c)?))?;
                }
            }
            for (p, chains) in definition.rbox.chains {
                for chain in chains {
                    insert(C::Chain {
                        head: pred(p),
                        body: chain.into_iter().map(pred).collect(),
                    })?;
                }
            }
            Ok(set)
        };
        let a = collect(left)?;
        let b = collect(right)?;
        check_time()?;
        Ok(RuleDiff {
            removed: a.difference(&b).cloned().collect(),
            added: b.difference(&a).cloned().collect(),
        })
    }
}
