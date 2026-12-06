//! Durable authoritative slot heads, independent proof supports and stream cursors.
use std::collections::{BTreeMap, BTreeSet};

use fjall::OwnedWriteBatch;
use ontobase_segment::witness::{Cursor, read_fact, write_fact};
use ontobase_traits::*;

use crate::{Branch, LocalStorage, action, backend, corrupt, invalid};

fn reserved_identity(scope: &[u8; 10], id: FactId) -> Vec<u8> {
    [scope.as_slice(), &[0], &id.to_be_bytes()].concat()
}

pub(super) fn descriptor_key(scope: &[u8; 10], id: FactId) -> Vec<u8> {
    [scope.as_slice(), &[0xff], &id.to_be_bytes()].concat()
}

pub(super) struct MemoryEffects {
    pub advance_epoch: bool,
    pub schema: SchemaEpoch,
    pub slot: Option<MemorySlot>,
    pub origins: BTreeMap<FactId, Vec<ExtractionSupport>>,
    pub checkpoint: Option<MemoryCheckpointUpdate>,
}

impl LocalStorage {
    /// Existing interval history cannot silently be adopted by an empty slot
    /// ledger. Require explicit migration of a nonempty legacy role.
    pub(super) fn check_managed_migration(
        &self,
        branch: &Branch,
        base: &SemanticSnapshot,
        next: &BTreeSet<u32>,
    ) -> Result<()> {
        let old = self.model(base.branch.tenant, base.schema)?;
        let empty = BTreeSet::new();
        let old = old
            .as_ref()
            .map_or(&empty, |m| &m.definition().functional_at_time);
        if !old.is_subset(next) {
            return Err(Error::Unsupported {
                operation: "release a managed timeline without migration",
            });
        }
        let added: BTreeSet<_> = next.difference(old).copied().collect();
        if added.is_empty() {
            return Ok(());
        }
        self.check_complete_stated(
            &SnapshotView {
                branch: base.branch.clone(),
                commit: base.commit,
                valid_at: None,
            },
            false,
        )?;
        let control = ActionControl::new(std::time::Duration::from_secs(30));
        let check = |row: &FactRecord| {
            control.check()?;
            if added.contains(&row.predicate.get()) {
                return Err(Error::Unsupported {
                    operation: "adopt prior facts as a managed timeline",
                });
            }
            Ok(())
        };
        for indexes in [&self.indexes, &self.rdf_indexes] {
            for row in indexes.versions(&self.db.snapshot(), &branch.scope) {
                check(&row?.1.fact)?;
            }
        }
        self.visit_media_identities(base, &control, check)
    }
    pub(super) fn receipt_space(&self, receipt: &action::PendingReceipt) -> &fjall::Keyspace {
        if receipt.memory.is_some() {
            &self.memory_receipts
        } else if receipt.rdf.is_some() {
            &self.rdf_receipts
        } else {
            &self.action_receipts
        }
    }

    pub(super) fn read_checkpoint(
        &self,
        scope: &[u8; 10],
        key: &[u8],
    ) -> Result<Option<MemoryCheckpoint>> {
        if key.is_empty() || key.len() > 4096 {
            return Err(invalid("memory checkpoint key", "outside bounds"));
        }
        self.memory_checkpoints
            .get([scope.as_slice(), key].concat())
            .map_err(|e| backend("read memory checkpoint", e))?
            .map(|v| {
                let (revision, _) = v
                    .split_first_chunk::<8>()
                    .ok_or_else(|| corrupt("memory checkpoint revision"))?;
                let revision = u64::from_be_bytes(*revision);
                Ok(MemoryCheckpoint {
                    revision,
                    value: Bytes::from_owner(v).slice(8..),
                })
            })
            .transpose()
    }

    pub(super) fn stage_checkpoint(
        &self,
        batch: &mut OwnedWriteBatch,
        scope: &[u8; 10],
        update: &MemoryCheckpointUpdate,
    ) -> Result<()> {
        let prior = self.read_checkpoint(scope, &update.key)?;
        update.validate(prior.as_ref())?;
        batch.insert(
            &self.memory_checkpoints,
            [scope.as_slice(), &update.key].concat(),
            [&update.revision.to_be_bytes()[..], &update.value].concat(),
        );
        Ok(())
    }

    pub(super) fn fetch_slot(
        &self,
        branch: &Branch,
        view: &SnapshotView,
        slot: MemorySlot,
    ) -> Result<Option<FactRecord>> {
        let key = |epoch: u64| {
            [
                branch.scope.as_slice(),
                &slot.subject.to_be_bytes(),
                &slot.predicate.to_be_bytes(),
                &epoch.to_be_bytes(),
            ]
            .concat()
        };
        self.memory_slots
            .range(key(0)..=key(view.commit.0))
            .next_back()
            .map(fjall::Guard::value)
            .transpose()
            .map_err(|e| backend("read memory slot", e))?
            .map(|raw| {
                let mut input = Cursor(&raw);
                let edit = read_fact(&mut input, view.branch.tenant)?;
                if edit.kind != ChangeKind::Insert
                    || !slot.contains(&edit.fact)
                    || !input.0.is_empty()
                {
                    return Err(corrupt("invalid memory slot record"));
                }
                Ok(edit.fact)
            })
            .transpose()
    }

    /// Runs on every proposed Stated write, for the same validated base that
    /// wins the CAS. A retry on a new schema repeats this check before SHACL.
    pub(super) fn check_memory_writes(
        &self,
        branch: &Branch,
        state: &SemanticSnapshot,
        writes: &WriteBatch,
        media: &media_v2::MediaBatch,
        effects: Option<&MemoryEffects>,
    ) -> Result<()> {
        if effects.is_some_and(|e| e.schema != state.schema) {
            return Err(Error::Fenced);
        }
        let model = self.model(state.branch.tenant, state.schema)?;
        let managed = |p: PredId| {
            model
                .as_ref()
                .is_some_and(|m| m.definition().functional_at_time.contains(&p.get()))
        };
        let slot = effects.and_then(|e| e.slot);
        if slot.is_some_and(|s| !managed(s.predicate)) {
            return Err(Error::Unsupported {
                operation: "undeclared managed memory slot",
            });
        }
        // Media fields and side-property blocks are never a slot authority.
        if writes
            .changes
            .iter()
            .any(|e| managed(e.fact.predicate) && !slot.is_some_and(|s| s.contains(&e.fact)))
            || media.fields.iter().any(|f| managed(f.fact.predicate))
            || writes
                .properties
                .iter()
                .any(|p| p.fields.keys().any(|id| managed(*id)))
        {
            return Err(Error::PermissionDenied);
        }
        if model.is_some_and(|m| !m.definition().functional_at_time.is_empty()) {
            for row in writes
                .changes
                .iter()
                .map(|e| &e.fact)
                .chain(media.fields.iter().map(|f| &f.fact))
            {
                if !slot.is_some_and(|s| s.contains(row))
                    && self
                        .memory_slots
                        .contains_key(reserved_identity(&branch.scope, row.handle.id))
                        .map_err(|e| backend("protect memory identity", e))?
                {
                    return Err(Error::PermissionDenied);
                }
            }
        }
        Ok(())
    }

    pub(super) fn stage_memory(
        &self,
        batch: &mut OwnedWriteBatch,
        branch: &Branch,
        state: &SemanticSnapshot,
        commit: CommitEpoch,
        writes: &WriteBatch,
        effects: &MemoryEffects,
    ) -> Result<()> {
        if let Some(slot) = effects.slot {
            let prior = self.fetch_slot(
                branch,
                &SnapshotView {
                    branch: state.branch.clone(),
                    commit: state.commit,
                    valid_at: None,
                },
                slot,
            )?;
            slot.validate_changes(prior.as_ref(), &writes.changes)?;
            if let Some(last) = writes
                .changes
                .iter()
                .rfind(|edit| slot.contains(&edit.fact))
            {
                let row = &last.fact;
                if row.valid.end().is_none() {
                    // Even a former identical SPO in another interval or an
                    // unrelated old assertion cannot lend its FactId to a new opening.
                    let prefix = [branch.scope.as_slice(), &row.handle.id.to_be_bytes()].concat();
                    if self
                        .action_ids
                        .prefix(prefix)
                        .next()
                        .map(fjall::Guard::key)
                        .transpose()
                        .map_err(|e| backend("check fresh memory identity", e))?
                        .is_some()
                        || writes
                            .changes
                            .iter()
                            .filter(|e| e.fact.handle.id == row.handle.id)
                            .count()
                            != 1
                    {
                        return Err(Error::MemoryTimelineConflict);
                    }
                    // Databases predating the identity index can contain retired
                    // rows with precisely the same SPO and ID.
                    if !self
                        .action_ids
                        .contains_key(branch.scope)
                        .map_err(|e| backend("read identity coverage", e))?
                    {
                        let check = |old: &FactRecord| {
                            if old.handle.id == row.handle.id {
                                return Err(Error::MemoryTimelineConflict);
                            }
                            Ok(())
                        };
                        for version in self.indexes.versions(&self.db.snapshot(), &branch.scope) {
                            check(&version?.1.fact)?;
                        }
                        self.visit_media_identities(
                            state,
                            &ActionControl::new(std::time::Duration::from_secs(30)),
                            check,
                        )?;
                    }
                    batch.insert(
                        &self.memory_slots,
                        reserved_identity(&branch.scope, row.handle.id),
                        [],
                    );
                }
                let key = [
                    branch.scope.as_slice(),
                    &slot.subject.to_be_bytes(),
                    &slot.predicate.to_be_bytes(),
                    &commit.0.to_be_bytes(),
                ]
                .concat();
                let mut encoded = Vec::new();
                write_fact(&mut encoded, state.branch.tenant, row, ChangeKind::Insert)?;
                batch.insert(&self.memory_slots, key, encoded);
            }
        }
        if let Some(update) = &effects.checkpoint {
            self.stage_checkpoint(batch, &branch.scope, update)?;
            if let Some(suffix) = update.key.strip_prefix(MEMORY_DESCRIPTOR_PREFIX) {
                let id = FactId::from_be_bytes(crate::record::fixed(suffix)?)
                    .map_err(|e| invalid("tier fact id", e.to_string()))?;
                let key = descriptor_key(&branch.scope, id);
                if !self
                    .memory_slots
                    .contains_key(&key)
                    .map_err(|e| backend("read tier creation epoch", e))?
                {
                    if commit <= state.commit
                        || !writes
                            .changes
                            .iter()
                            .any(|e| e.kind == ChangeKind::Insert && e.fact.handle.id == id)
                    {
                        return Err(invalid(
                            "memory descriptor",
                            "requires its first source fact write",
                        ));
                    }
                    batch.insert(
                        &self.memory_slots,
                        key,
                        [&commit.0.to_be_bytes()[..], &update.value].concat(),
                    );
                }
            }
        }
        let mut total = 0usize;
        for (target, supports) in &effects.origins {
            if supports.is_empty() {
                return Err(invalid("memory origins", "empty proof list"));
            }
            for support in supports {
                total = total.saturating_add(1 + support.evidence.len());
                if total > 65536 || supports.len() > 1024 || support.evidence.len() > 1024 {
                    return Err(invalid("memory origins", "proof budget exceeded"));
                }
                let evidence: BTreeSet<_> = support.evidence.iter().copied().collect();
                let guards = evidence
                    .iter()
                    .flat_map(|f| f.to_be_bytes())
                    .collect::<Vec<_>>();
                let suffix = blake3::hash(&guards);
                let key = [
                    branch.scope.as_slice(),
                    &target.to_be_bytes(),
                    &commit.0.to_be_bytes(),
                    &support.source.passage.to_be_bytes(),
                    &support.source.body.to_be_bytes(),
                    suffix.as_bytes(),
                ]
                .concat();
                batch.insert(&self.extraction_origins, key, guards);
                for id in evidence.into_iter().chain([support.source.body]) {
                    let reverse = [
                        branch.scope.as_slice(),
                        &id.to_be_bytes(),
                        &commit.0.to_be_bytes(),
                        &target.to_be_bytes(),
                    ]
                    .concat();
                    batch.insert(&self.memory_dependents, reverse, []);
                }
            }
        }
        Ok(())
    }
}
