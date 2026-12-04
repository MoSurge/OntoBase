//! Trusted-host requests for scoped, fenced memory transactions.
use std::collections::BTreeMap;

use crate::*;

/// Immutable per-fact tier descriptors follow their facts when a branch forks.
/// Access histories, stream offsets and receipts belong to their own incarnation.
pub const MEMORY_DESCRIPTOR_PREFIX: &[u8] = b"memory/tier/v1/";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MemorySlot {
    pub subject: NodeId,
    pub predicate: PredId,
}

impl MemorySlot {
    pub fn contains(self, row: &FactRecord) -> bool {
        row.subject == self.subject && row.predicate == self.predicate
    }

    /// Check the physical edits planned for this slot. The old row can only be
    /// shortened in place. A new row always has a fresh identity, even at an
    /// adjacent boundary or when the object recurs after a gap.
    pub fn validate_changes(
        self,
        prior: Option<&FactRecord>,
        changes: &[FactChange],
    ) -> Result<()> {
        let mut edits = changes.iter().filter(|e| self.contains(&e.fact));
        let Some(first) = edits.next() else {
            return Ok(());
        };
        let next = edits.next();
        if edits.next().is_some()
            || first.kind != ChangeKind::Insert
            || next.is_some_and(|e| e.kind != ChangeKind::Insert)
        {
            return Err(Error::MemoryTimelineConflict);
        }
        let (opening, earliest) = match prior {
            Some(old) if old.valid.end().is_none() => {
                let close = &first.fact;
                let Some(end) = close.valid.end() else {
                    return Err(Error::MemoryTimelineConflict);
                };
                if old.handle != close.handle
                    || old.object != close.object
                    || old.confidence != close.confidence
                    || old.props_ref != close.props_ref
                    || old.valid.start() != close.valid.start()
                {
                    return Err(Error::MemoryTimelineConflict);
                }
                if next.is_some_and(|e| e.fact.valid.start() != end || e.fact.object == old.object)
                {
                    return Err(Error::MemoryTimelineConflict);
                }
                (next, Some(end))
            }
            other => {
                if next.is_some() {
                    return Err(Error::MemoryTimelineConflict);
                }
                (Some(first), other.and_then(|r| r.valid.end()))
            }
        };
        if let Some(edit) = opening {
            let row = &edit.fact;
            if row.handle.kind != FactKind::Stated
                || row.valid.end().is_some()
                || earliest.is_some_and(|t| row.valid.start() < t)
                || prior.is_some_and(|old| old.handle.id == row.handle.id)
            {
                return Err(Error::MemoryTimelineConflict);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemoryCheckpoint {
    pub revision: u64,
    pub value: Bytes,
}

/// The bridge owns the bounded, versioned window encoding. The storage backend
/// scopes this key under the fenced tenant and branch incarnation.
#[derive(Clone, Debug)]
pub struct MemoryCheckpointUpdate {
    pub key: Bytes,
    pub expected: Option<u64>,
    pub revision: u64,
    pub value: Bytes,
}

impl MemoryCheckpointUpdate {
    pub fn validate(&self, current: Option<&MemoryCheckpoint>) -> Result<()> {
        if self.key.is_empty() || self.key.len() > 4096 || self.value.len() > 4 * 1024 * 1024 {
            return Err(Error::InvalidInput {
                field: "memory checkpoint",
                reason: "key or state outside bounds".into(),
            });
        }
        if let Some(suffix) = self.key.strip_prefix(MEMORY_DESCRIPTOR_PREFIX)
            && (suffix.len() != 8
                || suffix.first() != Some(&FactId::TAG)
                || self.expected.is_some()
                || self.revision != 1
                || self.value.is_empty()
                || self.value.len() > 2048)
        {
            return Err(Error::InvalidInput {
                field: "memory tier descriptor",
                reason: "requires an immutable per-fact binding".into(),
            });
        }
        if current.is_some_and(|c| c.revision == self.revision && c.value == self.value) {
            return Ok(());
        }
        if current.map(|c| c.revision) != self.expected
            || self.expected.is_some_and(|old| old >= self.revision)
        {
            return Err(Error::IdempotencyConflict);
        }
        Ok(())
    }
}

/// Produced by a trusted host after checking slot-wide authority and evidence.
/// Ordinary clients cannot supply trusted memory requests over a public protocol.
#[derive(Clone, Debug)]
pub struct MemoryCommit {
    /// Allocate a Stated epoch even for an otherwise control-only MVCC event.
    pub advance_epoch: bool,
    pub action: ActionCommit,
    pub lease: WriteLease,
    pub schema: SchemaEpoch,
    pub slot: Option<MemorySlot>,
    pub media: MediaBatch,
    /// Dictionary references proposed by the typed decoder, interned atomically.
    pub texts: BTreeMap<u64, String>,
    pub origins: BTreeMap<FactId, Vec<ExtractionSupport>>,
    pub checkpoint: Option<MemoryCheckpointUpdate>,
}
