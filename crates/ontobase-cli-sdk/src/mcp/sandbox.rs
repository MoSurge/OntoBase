use super::{
    schema::{items, stamp, string},
    tools::evidence,
    *,
};
use crate::wire::{self, TextMode};
use futures_util::TryStreamExt;
use ontobase_metamodel::{Datatype, OntologyDefinition};
use std::{collections::BTreeSet, ops::Bound};

fn datatype(model: &OntologyDefinition, p: PredId) -> Result<&Datatype> {
    if p.get() == model.abox.type_predicate {
        return Ok(&Datatype::Node);
    }
    model
        .tbox
        .predicates
        .get(&p.get())
        .map(|p| &p.datatype)
        .ok_or_else(|| invalid("predicate", "unknown catalog predicate"))
}
async fn triple(
    obj: &Value,
    ctx: &ActionContext<'_>,
    host: &OntoBase,
    texts: &mut BTreeMap<u64, String>,
) -> Result<ReasoningTriple> {
    let predicate = wire::pred(string(obj, "predicate")?)?;
    Ok(ReasoningTriple {
        subject: wire::node(string(obj, "subject")?)?,
        predicate,
        object: wire::decode_value(
            &obj["object"],
            datatype(ctx.model(), predicate)?,
            host.storage(),
            &ctx.context().snapshot.branch,
            TextMode::Overlay(texts),
        )
        .await?,
    })
}
async fn before(
    host: &OntoBase,
    ctx: &AuthContext,
    goal: ReasoningTriple,
    id: FactId,
    start: TimestampNs,
) -> Result<FactRecord> {
    let mut view = ctx.snapshot.clone();
    view.valid_at = None;
    let key = SpoKey {
        kind: FactKind::Stated,
        subject: goal.subject,
        predicate: goal.predicate,
        object: goal.object,
    };
    let mut rows = host
        .storage()
        .scan_spo(
            SpoRange {
                start: Bound::Included(key.clone()),
                end: Bound::Included(key),
            },
            view.clone(),
        )
        .await?;
    let mut visits = 0;
    while let Some(row) = rows.try_next().await? {
        visits += 1;
        if visits > GRAPH.max_edges {
            return Err(invalid("sandbox", "candidate budget exceeded"));
        }
        if row.committed_at > view.commit {
            return Err(Error::PermissionDenied);
        }
        let f = row.fact;
        if f.handle.tenant != view.branch.tenant
            || f.handle.kind != FactKind::Stated
            || f.subject != goal.subject
            || f.predicate != goal.predicate
            || f.object != goal.object
        {
            return Err(Error::PermissionDenied);
        }
        if f.handle.id == id && f.valid.start() == start {
            let auth = AuthContext {
                snapshot: view.clone(),
                ..ctx.clone()
            };
            let intervals = host
                .security()
                .historical_grants(&auth, std::slice::from_ref(&f.handle))
                .await?
                .into_rows(1)?;
            if !ValidInterval::union(intervals.into_iter().flatten().collect())
                .iter()
                .any(|allowed| allowed.intersection(f.valid) == Some(f.valid))
            {
                return Err(Error::PermissionDenied);
            }
            return Ok(f);
        }
    }
    Err(Error::PermissionDenied)
}
async fn wire_triple(
    t: ReasoningTriple,
    ctx: &ActionContext<'_>,
    host: &OntoBase,
    texts: &BTreeMap<u64, String>,
) -> Result<Value> {
    Ok(
        json!({"subject":wire::node_hex(t.subject),"predicate":format!("{:08x}",t.predicate.get()),"object":wire::encode_value(t.object,datatype(ctx.model(),t.predicate)?,host.storage(),&ctx.context().snapshot.branch,texts).await?}),
    )
}
async fn conflicts(
    records: &[ConflictRecord],
    leaves: &BTreeMap<FactId, TrustTier>,
    ctx: &ActionContext<'_>,
    host: &OntoBase,
    texts: &BTreeMap<u64, String>,
) -> Result<Vec<Value>> {
    let mut list = Vec::new();
    for row in records {
        let evidence = row
            .left_evidence
            .iter()
            .chain(&row.right_evidence)
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|id| {
                evidence(
                    id,
                    FactKind::Stated,
                    leaves
                        .get(&id)
                        .copied()
                        .unwrap_or(TrustTier::ExternalUntrusted),
                )
            })
            .collect::<Vec<_>>();
        list.push(json!({"kind":match row.kind{ConflictKind::DisjointClasses=>"disjoint_classes",ConflictKind::FunctionalProperty=>"functional_property"},"left":wire_triple(row.left,ctx,host,texts).await?,"right":wire_triple(row.right,ctx,host,texts).await?,"valid":{"start":row.valid.start.to_string(),"end":row.valid.end.map(|t|t.to_string())},"evidence":evidence}));
    }
    Ok(list)
}
pub(super) async fn simulate(
    host: &OntoBase,
    ctx: &mut ActionContext<'_>,
    id: &str,
    args: &Value,
    origin: TrustTier,
) -> Result<Value> {
    let mut texts = BTreeMap::new();
    let g = &args["goal"];
    let predicate = wire::pred(string(g, "predicate")?)?;
    let dt = datatype(ctx.model(), predicate)?;
    let subject = g["subject"].as_str().map(wire::node).transpose()?;
    let object = if let Some(v) = g.get("object") {
        Some(
            wire::decode_value(
                v,
                dt,
                host.storage(),
                &ctx.context().snapshot.branch,
                TextMode::Overlay(&mut texts),
            )
            .await?,
        )
    } else {
        None
    };
    let mut changes = Vec::new();
    for item in items(args, "delta")? {
        let kind = string(item, "op")?;
        let fact = if kind == "insert" {
            let src = &item["fact"];
            let value = triple(&src["triple"], ctx, host, &mut texts).await?;
            let end = &src["valid"]["end"];
            FactRecord {
                handle: FactHandle {
                    id: wire::fact_id(string(src, "fact_id")?)?,
                    tenant: ctx.context().snapshot.branch.tenant,
                    namespace: ctx.context().namespace.clone(),
                    kind: FactKind::Stated,
                    trust: origin,
                    policy_tags: Arc::new(ctx.context().policy_tags.clone()),
                },
                subject: value.subject,
                predicate: value.predicate,
                object: value.object,
                valid: ValidInterval::new(
                    stamp(&src["valid"]["start"])?,
                    if end.is_null() {
                        None
                    } else {
                        Some(stamp(end)?)
                    },
                )?,
                confidence: Confidence::ONE,
                props_ref: None,
            }
        } else {
            let t = triple(&item["triple"], ctx, host, &mut texts).await?;
            let mut old = before(
                host,
                ctx.context(),
                t,
                wire::fact_id(string(item, "fact_id")?)?,
                stamp(&item["valid_start_ns"])?,
            )
            .await?;
            if kind == "shorten" {
                let end = stamp(&item["end_ns"])?;
                if old.valid.end().is_some_and(|e| end >= e) {
                    return Err(invalid("end_ns", "must strictly shorten the interval"));
                }
                old.valid = ValidInterval::new(old.valid.start(), Some(end))?;
            }
            old
        };
        changes.push(FactChange {
            kind: if kind == "retract" {
                ChangeKind::Retract
            } else {
                ChangeKind::Insert
            },
            fact,
        });
    }
    let result = host
        .reasoner()
        .what_if_with_texts(
            ctx.context(),
            SandboxRequest {
                goal: L1Query {
                    subject,
                    predicate,
                    object,
                },
                delta: OverlayDelta { changes },
                budget: DecisionService::budget(),
            },
            &texts,
            host.security(),
        )
        .await?;
    ctx.include_evidence(result.trust.combine(origin));
    let mut added = Vec::new();
    let mut removed = Vec::new();
    for &t in &result.outcome.added {
        added.push(wire_triple(t, ctx, host, &texts).await?);
    }
    for &t in &result.outcome.removed {
        removed.push(wire_triple(t, ctx, host, &texts).await?);
    }
    Ok(
        json!({"context_id":id,"added":added,"removed":removed,"conflicts_added":conflicts(&result.outcome.conflicts_added,&result.leaves,ctx,host,&texts).await?,
        "conflicts_removed":conflicts(&result.outcome.conflicts_removed,&result.leaves,ctx,host,&texts).await?}),
    )
}
