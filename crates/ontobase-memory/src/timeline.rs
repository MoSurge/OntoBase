//! Compute the net Stated writes for a single forward-only authority slot.
use ontobase_id::{EncodedValue, FactId, TimestampNs};
use ontobase_traits::*;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct SlotCommand {
    pub generation: u64,
    pub schema: SchemaEpoch,
    pub key: Arc<str>,
    pub slot: MemorySlot,
    pub at: TimestampNs,
    pub value: Option<EncodedValue>,
    pub trust: TrustTier,
    pub policy_tags: Arc<PolicyTagSet>,
    pub origins: Vec<ExtractionSupport>,
}

pub struct SlotPlan {
    pub writes: WriteBatch,
    pub active: Option<FactId>,
}

/// `latest` includes the most recent closed version, even across an empty gap.
pub fn plan(
    cmd: &SlotCommand,
    ctx: &AuthContext,
    latest: Option<&FactRecord>,
    fresh: FactId,
) -> Result<SlotPlan> {
    let mut writes = WriteBatch::default();
    if let Some(old) = latest {
        if cmd.at < old.valid.end().unwrap_or(old.valid.start()) {
            return Err(Error::MemoryTimelineConflict);
        }
        if old.valid.end().is_none() {
            if cmd.value.as_ref() == Some(&old.object) {
                // Keeping this ID also keeps its immutable access policy and taint.
                if old.handle.trust != cmd.trust
                    || old.handle.policy_tags != cmd.policy_tags
                    || old.handle.namespace != ctx.namespace
                {
                    return Err(Error::PermissionDenied);
                }
                return Ok(SlotPlan {
                    writes,
                    active: Some(old.handle.id),
                });
            }
            if cmd.at == old.valid.start() {
                return Err(Error::MemoryTimelineConflict);
            }
            let mut closed = old.clone();
            closed.valid = ValidInterval::new(old.valid.start(), Some(cmd.at))?;
            writes.changes.push(FactChange {
                kind: ChangeKind::Insert,
                fact: closed,
            });
        }
    }
    if let Some(value) = &cmd.value {
        writes.changes.push(FactChange {
            kind: ChangeKind::Insert,
            fact: FactRecord {
                handle: FactHandle {
                    id: fresh,
                    tenant: ctx.snapshot.branch.tenant,
                    namespace: ctx.namespace.clone(),
                    kind: FactKind::Stated,
                    trust: cmd.trust,
                    policy_tags: cmd.policy_tags.clone(),
                },
                subject: cmd.slot.subject,
                predicate: cmd.slot.predicate,
                object: *value,
                valid: ValidInterval::new(cmd.at, None)?,
                confidence: Confidence::ONE,
                props_ref: None,
            },
        });
    }
    Ok(SlotPlan {
        writes,
        active: cmd.value.as_ref().map(|_| fresh),
    })
}
