use std::{collections::BTreeSet, ops::Bound, sync::Arc};

use futures_util::StreamExt;
use ontobase_traits::*;

use crate::{CandidateEffect, SandboxFault};

pub(crate) async fn authorize(
    storage: &dyn StorageBackend,
    security: &dyn SecurityEvaluator,
    ctx: &AuthContext,
    spec: &ActionSpec,
    effects: Vec<CandidateEffect>,
    taint: TrustTier,
    mut rows_left: usize,
) -> Result<WriteBatch> {
    if spec.risk == ActionRisk::ReadOnly && !effects.is_empty() {
        return Err(Error::PermissionDenied);
    }
    let mut prior = Vec::new();
    let mut writes = WriteBatch::default();
    let mut keys = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let mut history = ctx.snapshot.clone();
    history.valid_at = None;
    let tags = Arc::new(ctx.policy_tags.clone());
    for effect in effects {
        let key = SpoKey {
            kind: FactKind::Stated,
            subject: effect.subject,
            predicate: effect.predicate,
            object: effect.object,
        };
        if !keys.insert((key.subject, key.predicate, key.object, effect.valid.start()))
            || !ids.insert(effect.id)
        {
            return Err(SandboxFault::Abi.into());
        }
        let range = SpoRange {
            start: Bound::Included(key.clone()),
            end: Bound::Included(key),
        };
        let mut stream = storage.scan_spo(range, history.clone()).await?;
        let mut previous = None;
        while let Some(row) = stream.next().await {
            rows_left = rows_left.checked_sub(1).ok_or(SandboxFault::Work)?;
            let row = row?.fact;
            if row.handle.tenant != history.branch.tenant
                || row.handle.kind != FactKind::Stated
                || (row.subject, row.predicate, row.object)
                    != (effect.subject, effect.predicate, effect.object)
            {
                return Err(Error::PermissionDenied);
            }
            if row.valid.start() == effect.valid.start() {
                if previous.is_some() {
                    return Err(Error::PermissionDenied);
                }
                previous = Some(row);
            }
        }
        let fact = if let Some(mut old) = previous {
            if old.handle.id != effect.id || old.handle.namespace != ctx.namespace {
                return Err(Error::PermissionDenied);
            }
            prior.push(old.clone());
            if effect.kind == ChangeKind::Insert {
                old.valid = effect.valid;
                old.handle.trust = old.handle.trust.combine(taint);
            }
            old
        } else {
            if effect.kind == ChangeKind::Retract {
                return Err(Error::PermissionDenied);
            }
            FactRecord {
                handle: FactHandle {
                    id: effect.id,
                    tenant: history.branch.tenant,
                    namespace: ctx.namespace.clone(),
                    kind: FactKind::Stated,
                    trust: taint,
                    policy_tags: tags.clone(),
                },
                subject: effect.subject,
                predicate: effect.predicate,
                object: effect.object,
                valid: effect.valid,
                confidence: Confidence::ONE,
                props_ref: None,
            }
        };
        writes.changes.push(FactChange {
            kind: effect.kind,
            fact,
        });
    }
    if !writes.changes.is_empty() {
        security
            .authorize_action_effects(ctx, spec, &prior, &writes.changes)
            .await?;
    }
    Ok(writes)
}
