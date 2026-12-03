//! Catalog operations admitted by the installed security plugin.
use crate::OntoBase;
use ontobase_id::Value;
use ontobase_metamodel::{Datatype, OntologyDefinition};
use ontobase_query::QuerySession;
use ontobase_segment::graph::GraphBudget;
use ontobase_traits::*;
use std::sync::Arc;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

#[derive(Clone, Copy)]
pub enum ClosureSelection {
    RulesOnly,
    All,
    Predicate(PredId),
}

pub struct DiffOptions {
    pub closure: ClosureSelection,
    pub graph: GraphBudget,
    pub budget: ReasoningBudget,
}

/// Logical keys compare across independently allocated dictionaries and decimal scales.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConclusionObject {
    Inline(EncodedValue),
    Text(Arc<str>),
    Decimal { coefficient: i128, scale: u8 },
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConclusionTriple {
    pub subject: NodeId,
    pub predicate: PredId,
    pub object: ConclusionObject,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConclusionChange {
    pub added: bool,
    pub triple: ConclusionTriple,
    pub valid: ValidInterval,
}

/// Owned pages retain their two pinned snapshots even when either live head advances.
pub struct EntailmentDiff {
    pub left: DiffSnapshot,
    pub right: DiffSnapshot,
    pub valid_at: Option<TimestampNs>,
    pub rules: RuleDiff,
    pub conclusions: Vec<ConclusionChange>,
}
impl EntailmentDiff {
    pub fn page(&self, offset: usize, limit: usize) -> &[ConclusionChange] {
        let start = offset.min(self.conclusions.len());
        &self.conclusions[start..start.saturating_add(limit).min(self.conclusions.len())]
    }
}
fn budget_error(epoch: CommitEpoch, resource: &'static str, used: usize, limit: usize) -> Error {
    Error::ReasoningBudget {
        epoch,
        stratum: None,
        rule: None,
        resource,
        used,
        limit,
    }
}
impl OntoBase {
    pub async fn list_branches(
        &self,
        ctx: &AuthContext,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<BranchVersion>> {
        let b = &ctx.snapshot.branch;
        self.security()
            .authorize_catalog(ctx, b, CatalogPermission::ListBranches)
            .await?;
        self.catalog().list_branches(b.tenant, after, limit).await
    }
    pub async fn delete_branch(&self, ctx: &AuthContext, expected: &BranchVersion) -> Result<()> {
        if expected.branch.tenant != ctx.snapshot.branch.tenant {
            return Err(Error::PermissionDenied);
        }
        self.security()
            .authorize_catalog(ctx, &expected.branch, CatalogPermission::DeleteBranch)
            .await?;
        self.catalog().delete_branch(expected).await
    }

    /// Each host may have a branch-bound scheduler. Both must belong to the same catalog.
    pub async fn diff_entailment(
        &self,
        right_host: &OntoBase,
        ctx: &AuthContext,
        left: DiffSnapshot,
        right: DiffSnapshot,
        opts: DiffOptions,
    ) -> Result<EntailmentDiff> {
        if !std::sync::Arc::ptr_eq(&self.plugins.catalog, &right_host.plugins.catalog)
            || ctx.snapshot.branch != left.version.branch
            || ctx.snapshot.commit != left.version.head
            || left.version.branch.tenant != right.version.branch.tenant
        {
            return Err(Error::PermissionDenied);
        }
        let run = async {
            let mut rhs = ctx.clone();
            rhs.snapshot.branch = right.version.branch.clone();
            rhs.snapshot.commit = right.version.head;
            for (host, access, pin) in [(self, ctx, &left), (right_host, &rhs, &right)] {
                host.security()
                    .authorize_catalog(access, &pin.version.branch, CatalogPermission::ReadRules)
                    .await?;
            }
            let started = Instant::now();
            let mut budget = opts.budget;
            // Split request-wide limits across two pins, two schema reads, two closure
            // scans, rule comparison and the final normalized difference.
            budget.max_bytes /= 8;
            budget.max_candidates /= 8;
            budget.max_derived /= 8;
            let graph = GraphBudget {
                max_nodes: opts.graph.max_nodes / 2,
                max_edges: opts.graph.max_edges / 2,
                max_segments: opts.graph.max_segments / 2,
            };
            let mut predicates = BTreeSet::new();
            let mut sessions = Vec::new();
            for (host, access, pin) in [(self, ctx, &left), (right_host, &rhs, &right)] {
                budget.timeout = opts.budget.timeout.saturating_sub(started.elapsed());
                let session = host
                    .query_engine(Default::default())?
                    .open(
                        access.clone(),
                        EntailmentRead::EventualSnapshot,
                        graph,
                        budget,
                    )
                    .await?;
                if session.context().snapshot.commit != pin.version.head {
                    return Err(Error::NotEntailed {
                        requested: pin.version.head,
                        available: Some(session.context().snapshot.commit),
                    });
                }
                if session.schema_epoch() != pin.version.schema
                    || session.catalog_program() != Some(pin.rules)
                {
                    return Err(Error::Unsupported {
                        operation: "recover exact catalog program",
                    });
                }
                let mut scales = BTreeMap::new();
                // Cap decoded schema scratch separately from encoded bytes.
                let raw = host
                    .catalog()
                    .read_ontology_bounded(&pin.version, budget.max_bytes / 16)
                    .await?;
                if let Some(raw) = raw {
                    if raw.len() > budget.max_bytes / 16 {
                        return Err(budget_error(
                            pin.version.head,
                            "schema bytes",
                            raw.len(),
                            budget.max_bytes / 16,
                        ));
                    }
                    let model =
                        OntologyDefinition::from_bytes(&raw).map_err(|e| Error::InvalidInput {
                            field: "catalog model",
                            reason: e.to_string(),
                        })?;
                    if matches!(opts.closure, ClosureSelection::All) {
                        predicates.insert(PredId::new(model.abox.type_predicate));
                        predicates.extend(model.tbox.predicates.keys().copied().map(PredId::new));
                    }
                    for (p, prop) in &model.tbox.predicates {
                        if let Datatype::Decimal128 { scale } = prop.datatype {
                            scales.insert(
                                PredId::new(*p),
                                DecimalScale::new(scale).map_err(|e| Error::InvalidInput {
                                    field: "catalog scale",
                                    reason: e.to_string(),
                                })?,
                            );
                        }
                    }
                } else if pin.version.schema != SchemaEpoch(0) {
                    return Err(Error::Unsupported {
                        operation: "recover catalog model",
                    });
                }
                sessions.push((host, session, scales));
            }
            if let ClosureSelection::Predicate(p) = opts.closure {
                predicates.insert(p);
            }
            budget.timeout = opts.budget.timeout.saturating_sub(started.elapsed());
            let rules = self.catalog().diff_rules(&left, &right, budget).await?;
            let mut both = Vec::new();
            for (host, session, scales) in sessions {
                budget.timeout = opts.budget.timeout.saturating_sub(started.elapsed());
                both.push(
                    collect(
                        host.storage(),
                        &session,
                        &predicates,
                        matches!(opts.closure, ClosureSelection::All),
                        &scales,
                        budget,
                    )
                    .await?,
                );
            }
            let mut changes = Vec::new();
            for (added, own, other) in [(false, &both[0], &both[1]), (true, &both[1], &both[0])] {
                for (key, spans) in own {
                    deadline(started, opts.budget.timeout)?;
                    let visits = spans
                        .len()
                        .saturating_add(other.get(key).map_or(0, Vec::len))
                        .saturating_add(1);
                    debit(
                        &mut budget.max_candidates,
                        visits,
                        left.version.head,
                        "diff projection visits",
                    )?;
                    let empty = &[][..];
                    let remove = other.get(key).map(Vec::as_slice).unwrap_or(empty);
                    for valid in subtract(spans, remove)? {
                        debit(
                            &mut budget.max_derived,
                            1,
                            left.version.head,
                            "diff projection rows",
                        )?;
                        debit(
                            &mut budget.max_bytes,
                            size_of::<ConclusionChange>(),
                            left.version.head,
                            "diff projection bytes",
                        )?;
                        changes.push(ConclusionChange {
                            added,
                            triple: key.clone(),
                            valid,
                        });
                    }
                }
            }
            deadline(started, opts.budget.timeout)?;
            Ok(EntailmentDiff {
                left,
                right,
                valid_at: ctx.snapshot.valid_at,
                rules,
                conclusions: changes,
            })
        };
        tokio::time::timeout(opts.budget.timeout, run)
            .await
            .map_err(|_| Error::Timeout {
                operation: "diff entailment",
                timeout: opts.budget.timeout,
            })?
    }
}

fn deadline(started: Instant, limit: std::time::Duration) -> Result<()> {
    if started.elapsed() >= limit {
        Err(Error::Timeout {
            operation: "diff entailment",
            timeout: limit,
        })
    } else {
        Ok(())
    }
}
fn debit(
    counter: &mut usize,
    used: usize,
    epoch: CommitEpoch,
    resource: &'static str,
) -> Result<()> {
    *counter = counter
        .checked_sub(used)
        .ok_or_else(|| budget_error(epoch, resource, used, *counter))?;
    Ok(())
}

async fn collect(
    storage: &dyn StorageBackend,
    session: &QuerySession,
    predicates: &BTreeSet<PredId>,
    all: bool,
    scales: &BTreeMap<PredId, DecimalScale>,
    mut budget: ReasoningBudget,
) -> Result<BTreeMap<ConclusionTriple, Vec<ValidInterval>>> {
    let mut result = BTreeMap::<_, Vec<_>>::new();
    let started = Instant::now();
    let timeout = budget.timeout;
    let epoch = session.context().snapshot.commit;
    if !all && predicates.is_empty() {
        return Ok(result);
    }
    let facts = session.conclusions(predicates, all, budget).await?;
    let bytes = facts
        .len()
        .saturating_mul(size_of::<FactRecord>() + size_of::<ConclusionChange>());
    debit(&mut budget.max_bytes, bytes, epoch, "diff projection bytes")?;
    for fact in facts {
        deadline(started, timeout)?;
        let object = match fact
            .object
            .decode(scales.get(&fact.predicate).copied())
            .map_err(|e| Error::InvalidInput {
                field: "diff object",
                reason: e.to_string(),
            })? {
            Value::DictRef(id) => {
                let text = storage
                    .resolve_text_bounded(&session.context().snapshot, id, budget.max_bytes)
                    .await?;
                debit(&mut budget.max_bytes, text.len(), epoch, "diff text bytes")?;
                ConclusionObject::Text(Arc::from(text))
            }
            Value::ShortStr(text) => ConclusionObject::Text(text.into()),
            Value::Decimal128(value) => {
                let mut coefficient = value.coefficient();
                let mut scale = value.scale().get();
                while scale > 0 && coefficient % 10 == 0 {
                    coefficient /= 10;
                    scale -= 1;
                }
                ConclusionObject::Decimal { coefficient, scale }
            }
            _ => ConclusionObject::Inline(fact.object),
        };
        let key = ConclusionTriple {
            subject: fact.subject,
            predicate: fact.predicate,
            object,
        };
        let range = match session.context().snapshot.valid_at {
            Some(at) => ValidInterval::at(at),
            None => fact.valid,
        };
        result.entry(key).or_default().push(range);
    }
    for spans in result.values_mut() {
        *spans = ValidInterval::union(std::mem::take(spans));
    }
    Ok(result)
}

fn subtract(a: &[ValidInterval], b: &[ValidInterval]) -> Result<Vec<ValidInterval>> {
    let mut out = Vec::new();
    let mut index = 0;
    for span in a {
        let mut start = span.start();
        while index < b.len() && b[index].end().is_some_and(|end| end <= start) {
            index += 1;
        }
        let mut cursor = index;
        let mut exhausted = false;
        while let Some(other) = b.get(cursor) {
            if span.end().is_some_and(|end| other.start() >= end) {
                break;
            }
            if other.start() > start {
                out.push(ValidInterval::new(start, Some(other.start()))?);
            }
            match other.end() {
                Some(end) if span.end().is_none_or(|limit| end < limit) => {
                    start = start.max(end);
                    cursor += 1;
                }
                _ => {
                    exhausted = true;
                    break;
                }
            }
        }
        index = cursor;
        if !exhausted {
            out.push(ValidInterval::new(start, span.end())?);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn differences_are_exact_and_include_the_final_tick() {
        let v = |a: i64, b: Option<i64>| {
            ValidInterval::new(TimestampNs(a), b.map(TimestampNs)).unwrap()
        };
        assert_eq!(
            subtract(
                &[ValidInterval::ALL],
                &[v(0, Some(5)), v(7, Some(i64::MAX))]
            )
            .unwrap(),
            [v(i64::MIN, Some(0)), v(5, Some(7)), v(i64::MAX, None)]
        );
    }
}
