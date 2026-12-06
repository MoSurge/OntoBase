//! Independent, in-memory MVCC backend for downstream composition tests.
use super::*;
use futures_util::stream;
use ontobase_metamodel::{
    CompiledOntology, HierarchyBudget,
    validation::{ValidationBudget, ValidationError, validate_batch},
};
use std::{
    collections::{BTreeMap, HashMap},
    ops::RangeBounds,
    sync::Mutex,
};

#[derive(Default)]
struct State {
    media: BTreeMap<CommitEpoch, MediaBatch>,
    journal: BTreeMap<CommitEpoch, StatedCommit>,
    inferred: BTreeMap<CommitEpoch, (EntailedCheckpoint, Vec<FactChange>)>,
    receipts: HashMap<ActionReceiptKey, ([u8; 32], ActionReceipt)>,
    dictionary: BTreeMap<u64, String>,
    memory_receipts: HashMap<ActionReceiptKey, ([u8; 32], ActionReceipt)>,
    checkpoints: BTreeMap<Vec<u8>, MemoryCheckpoint>,
    origins: BTreeMap<(FactId, CommitEpoch), Vec<ExtractionSupport>>,
    descriptors: BTreeMap<FactId, (CommitEpoch, Bytes)>,
    lease: Option<(WriteLease, std::time::Instant)>,
}
pub(super) struct Memory {
    branch: BranchName,
    ontology: Bytes,
    model: CompiledOntology,
    state: Mutex<State>,
}

impl Memory {
    fn check_lease(state: &State, lease: &WriteLease) -> Result<()> {
        match &state.lease {
            Some((issued, expiry)) if issued.same_grant(lease) => {
                if *expiry > std::time::Instant::now() {
                    Ok(())
                } else {
                    Err(Error::LeaseExpired)
                }
            }
            _ => Err(Error::Fenced),
        }
    }
    fn check_managed(&self, writes: &WriteBatch, slot: Option<MemorySlot>) -> Result<()> {
        if writes.changes.iter().any(|e| {
            self.model
                .definition()
                .functional_at_time
                .contains(&e.fact.predicate.get())
                && !slot.is_some_and(|s| s.contains(&e.fact))
        }) {
            return Err(Error::PermissionDenied);
        }
        Ok(())
    }
    pub fn new(branch: BranchName, model: &OntologyDefinition) -> Self {
        let epoch = CommitEpoch(1);
        let journal = [(
            epoch,
            StatedCommit {
                epoch,
                schema: SchemaEpoch(model.epoch),
                changes: vec![],
            },
        )]
        .into();
        Self {
            branch,
            model: model.compile(HierarchyBudget::default()).unwrap(),
            ontology: model.to_bytes().unwrap().into(),
            state: Mutex::new(State {
                journal,
                ..Default::default()
            }),
        }
    }
    async fn validate(&self, at: CommitEpoch, batch: &WriteBatch) -> Result<()> {
        if batch.changes.iter().any(|e| {
            e.fact.handle.kind != FactKind::Stated || e.fact.handle.tenant != self.branch.tenant
        }) {
            return Err(Error::PermissionDenied);
        }
        let view = SnapshotView {
            branch: self.branch.clone(),
            commit: at,
            valid_at: None,
        };
        let violations =
            validate_batch(&self.model, self, &view, batch, ValidationBudget::default())
                .await
                .map_err(|e| match e {
                    ValidationError::Storage(e) => e,
                    other => Error::Backend {
                        operation: "validate memory action",
                        source: Box::new(other),
                    },
                })?;
        if violations.is_empty() {
            Ok(())
        } else {
            Err(Error::ConstraintViolations { violations })
        }
    }
    fn scoped(&self, branch: &BranchName) -> Result<()> {
        if branch == &self.branch {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    fn rows(&self, view: &SnapshotView) -> Result<Vec<CommittedFact>> {
        self.scoped(&view.branch)?;
        let state = self.state.lock().unwrap();
        let mut live = BTreeMap::new();
        let mut apply = |epoch, edits: &[FactChange]| {
            for edit in edits {
                let f = &edit.fact;
                let slot = (
                    f.handle.kind as u8,
                    f.subject,
                    f.predicate,
                    f.object,
                    f.valid.start(),
                );
                match edit.kind {
                    ChangeKind::Insert => {
                        live.insert(
                            slot,
                            CommittedFact {
                                fact: f.clone(),
                                committed_at: epoch,
                            },
                        );
                    }
                    ChangeKind::Retract => {
                        live.remove(&slot);
                    }
                }
            }
        };
        for (&epoch, source) in state.journal.range(..=view.commit) {
            apply(epoch, &source.changes);
        }
        for (&epoch, (_, edits)) in state.inferred.range(..=view.commit) {
            apply(epoch, edits);
        }
        Ok(live
            .into_values()
            .filter(|r| view.valid_at.is_none_or(|t| r.fact.valid.contains(t)))
            .collect())
    }
    fn append(
        state: &mut State,
        writes: WriteBatch,
        expected: Option<CommitEpoch>,
    ) -> Result<CommitEpoch> {
        let head = *state.journal.last_key_value().unwrap().0;
        if let Some(expected) = expected
            && expected != head
        {
            return Err(Error::Conflict {
                expected,
                actual: head,
            });
        }
        assert!(writes.properties.is_empty());
        if writes.changes.is_empty() {
            return Ok(head);
        }
        let epoch = CommitEpoch(head.0 + 1);
        state.journal.insert(
            epoch,
            StatedCommit {
                epoch,
                schema: SchemaEpoch(1),
                changes: writes.changes,
            },
        );
        Ok(epoch)
    }
}

fn stream_rows(rows: impl Iterator<Item = CommittedFact>) -> FactStream {
    Box::pin(stream::iter(rows.map(Ok).collect::<Vec<_>>()))
}
fn spo(k: &SpoKey) -> (u8, NodeId, PredId, EncodedValue) {
    (k.kind as u8, k.subject, k.predicate, k.object)
}
fn checked_receipt(
    state: &State,
    key: &ActionReceiptKey,
    hash: [u8; 32],
) -> Result<Option<ActionReceipt>> {
    match state.receipts.get(key) {
        Some((h, receipt)) if *h == hash => Ok(Some(receipt.clone())),
        Some(_) => Err(Error::IdempotencyConflict),
        None => Ok(None),
    }
}
#[async_trait]
impl CatalogControlPlane for Memory {
    async fn branch_version(&self, branch: &BranchName) -> Result<BranchVersion> {
        let manifest = self.read_manifest(branch, None).await?;
        Ok(BranchVersion {
            branch: branch.clone(),
            generation: 1,
            head: manifest.commit,
            schema: manifest.schema,
        })
    }
    async fn read_manifest(
        &self,
        branch: &BranchName,
        at: Option<CommitEpoch>,
    ) -> Result<SemanticSnapshot> {
        self.scoped(branch)?;
        let state = self.state.lock().unwrap();
        let epoch = state
            .journal
            .range(..=at.unwrap_or(CommitEpoch(u64::MAX)))
            .next_back()
            .ok_or_else(|| Error::NotFound {
                kind: "manifest",
                key: format!("{at:?}"),
            })?
            .0;
        Ok(SemanticSnapshot {
            branch: branch.clone(),
            commit: *epoch,
            schema: SchemaEpoch(1),
            segment_checkpoint: CommitEpoch(0),
            segments: Arc::default(),
            lake: None,
        })
    }
    async fn read_ontology(&self, tenant: TenantId, schema: SchemaEpoch) -> Result<Option<Bytes>> {
        Ok((tenant == self.branch.tenant && schema == SchemaEpoch(1))
            .then(|| self.ontology.clone()))
    }
    fn current_tbox(&self, _: TenantId, _: &BranchName) -> Result<Arc<ImmutableTBox>> {
        Err(Error::Unsupported {
            operation: "legacy TBox",
        })
    }
    async fn commit_manifest(&self, _: ManifestDelta) -> Result<SemanticSnapshot> {
        Err(Error::Unsupported {
            operation: "fixture schema replacement",
        })
    }
    async fn create_branch(&self, _: &BranchName, _: &BranchName) -> Result<BranchMeta> {
        Err(Error::Unsupported {
            operation: "fixture branch creation",
        })
    }
}
#[async_trait]
impl ProtectedEvidenceV1 for Memory {
    async fn lineage(
        &self,
        view: &SnapshotView,
        ids: &[FactId],
    ) -> Result<Vec<Vec<ExtractionSupport>>> {
        self.extraction_supports(view, ids).await
    }
    async fn descriptors(&self, view: &SnapshotView, ids: &[FactId]) -> Result<Vec<Option<Bytes>>> {
        self.memory_descriptors(view, ids).await
    }
    async fn witnesses(&self, view: &SnapshotView, ids: &[FactId]) -> Result<Vec<FactRecord>> {
        self.decision_facts(view, ids).await
    }
}

#[async_trait]
impl StorageBackend for Memory {
    fn protected_evidence_v1(&self) -> Result<&dyn ProtectedEvidenceV1> {
        Ok(self)
    }

    async fn acquire_write_lease(
        &self,
        branch: &BranchVersion,
        ttl: std::time::Duration,
    ) -> Result<WriteLease> {
        self.scoped(&branch.branch)?;
        if branch.generation != 1 {
            return Err(Error::Fenced);
        }
        let mut state = self.state.lock().unwrap();
        let token = state.lease.as_ref().map_or(1, |(old, _)| old.token + 1);
        let lease = WriteLease::issued(self.branch.clone(), 1, token);
        state.lease = Some((lease.clone(), std::time::Instant::now() + ttl));
        Ok(lease)
    }
    async fn memory_slot(
        &self,
        view: &SnapshotView,
        slot: MemorySlot,
    ) -> Result<Option<FactRecord>> {
        let history = SnapshotView {
            valid_at: None,
            ..view.clone()
        };
        Ok(self
            .rows(&history)?
            .into_iter()
            .map(|r| r.fact)
            .filter(|f| f.handle.kind == FactKind::Stated && slot.contains(f))
            .max_by_key(|f| f.valid.start()))
    }
    async fn lookup_memory_receipt(
        &self,
        key: &ActionReceiptKey,
        hash: [u8; 32],
    ) -> Result<Option<ActionReceipt>> {
        self.scoped(&key.branch)?;
        match self.state.lock().unwrap().memory_receipts.get(key) {
            Some((h, r)) if *h == hash => Ok(Some(r.clone())),
            Some(_) => Err(Error::IdempotencyConflict),
            None => Ok(None),
        }
    }
    async fn extraction_supports(
        &self,
        view: &SnapshotView,
        ids: &[FactId],
    ) -> Result<Vec<Vec<ExtractionSupport>>> {
        self.scoped(&view.branch)?;
        let state = self.state.lock().unwrap();
        Ok(ids
            .iter()
            .map(|id| {
                state
                    .origins
                    .range((*id, CommitEpoch(0))..=(*id, view.commit))
                    .flat_map(|(_, proofs)| proofs.iter().cloned())
                    .collect()
            })
            .collect())
    }
    async fn decision_facts(&self, view: &SnapshotView, ids: &[FactId]) -> Result<Vec<FactRecord>> {
        Ok(self
            .rows(view)?
            .into_iter()
            .map(|r| r.fact)
            .filter(|r| r.handle.kind == FactKind::Stated && ids.contains(&r.handle.id))
            .collect())
    }
    async fn memory_dependents(
        &self,
        view: &SnapshotView,
        source: FactId,
        limit: usize,
    ) -> Result<Vec<FactId>> {
        self.scoped(&view.branch)?;
        let state = self.state.lock().unwrap();
        let ids: std::collections::BTreeSet<_> = state
            .origins
            .iter()
            .filter_map(|(&(id, e), p)| {
                (e <= view.commit
                    && p.iter()
                        .any(|p| p.source.body == source || p.evidence.contains(&source)))
                .then_some(id)
            })
            .collect();
        if ids.len() > limit {
            return Err(Error::InvalidInput {
                field: "memory dependents",
                reason: "budget exhausted".into(),
            });
        }
        Ok(ids.into_iter().collect())
    }
    async fn memory_descriptors(
        &self,
        view: &SnapshotView,
        ids: &[FactId],
    ) -> Result<Vec<Option<Bytes>>> {
        self.scoped(&view.branch)?;
        let state = self.state.lock().unwrap();
        Ok(ids
            .iter()
            .map(|id| {
                state
                    .descriptors
                    .get(id)
                    .filter(|(e, _)| *e <= view.commit)
                    .map(|(_, v)| v.clone())
            })
            .collect())
    }
    async fn memory_checkpoint(
        &self,
        branch: &BranchVersion,
        key: &[u8],
    ) -> Result<Option<MemoryCheckpoint>> {
        self.scoped(&branch.branch)?;
        if branch.generation != 1 {
            return Err(Error::Fenced);
        }
        Ok(self.state.lock().unwrap().checkpoints.get(key).cloned())
    }
    async fn checkpoint_memory(
        &self,
        branch: &BranchVersion,
        lease: &WriteLease,
        update: MemoryCheckpointUpdate,
    ) -> Result<()> {
        self.scoped(&branch.branch)?;
        let mut state = self.state.lock().unwrap();
        Self::check_lease(&state, lease)?;
        if branch.generation != 1 || branch.schema != SchemaEpoch(1) {
            return Err(Error::Fenced);
        }
        update.validate(state.checkpoints.get(update.key.as_ref()))?;
        state.checkpoints.insert(
            update.key.to_vec(),
            MemoryCheckpoint {
                revision: update.revision,
                value: update.value,
            },
        );
        Ok(())
    }
    async fn commit_memory(&self, req: MemoryCommit) -> Result<ActionReceipt> {
        let a = req.action;
        if let Some(r) = self.lookup_memory_receipt(&a.key, a.request_hash).await? {
            return Ok(r);
        }
        self.check_managed(&a.writes, req.slot)?;
        if req.schema != SchemaEpoch(1) {
            return Err(Error::Fenced);
        }
        if let Some(slot) = req.slot {
            if !self
                .model
                .definition()
                .functional_at_time
                .contains(&slot.predicate.get())
            {
                return Err(Error::PermissionDenied);
            }
            let view = SnapshotView {
                branch: self.branch.clone(),
                commit: a.expected_head,
                valid_at: None,
            };
            slot.validate_changes(
                self.memory_slot(&view, slot).await?.as_ref(),
                &a.writes.changes,
            )?;
        }
        self.validate(a.expected_head, &a.writes).await?;
        let mut state = self.state.lock().unwrap();
        Self::check_lease(&state, &req.lease)?;
        a.control.check()?;
        if let Some((hash, r)) = state.memory_receipts.get(&a.key) {
            return if *hash == a.request_hash {
                Ok(r.clone())
            } else {
                Err(Error::IdempotencyConflict)
            };
        }
        if let Some(update) = &req.checkpoint {
            update.validate(state.checkpoints.get(update.key.as_ref()))?;
        }
        let descriptor = if let Some((key, update)) = req
            .checkpoint
            .as_ref()
            .and_then(|u| u.key.strip_prefix(MEMORY_DESCRIPTOR_PREFIX).map(|k| (k, u)))
        {
            let id = key
                .try_into()
                .ok()
                .and_then(|b| FactId::from_be_bytes(b).ok())
                .ok_or(Error::PermissionDenied)?;
            if !state.descriptors.contains_key(&id)
                && !a
                    .writes
                    .changes
                    .iter()
                    .any(|c| c.kind == ChangeKind::Insert && c.fact.handle.id == id)
            {
                return Err(Error::PermissionDenied);
            }
            Some((id, update.value.clone()))
        } else {
            None
        };
        if req
            .texts
            .iter()
            .any(|(id, text)| state.dictionary.get(id).is_some_and(|old| old != text))
        {
            return Err(Error::IdempotencyConflict);
        }
        let had_changes = !a.writes.changes.is_empty();
        let advance = req.advance_epoch
            || !req.origins.is_empty()
            || !req.media.fields.is_empty()
            || !req.media.nodes.is_empty();
        let mut commit = Self::append(&mut state, a.writes, Some(a.expected_head))?;
        if !had_changes && advance {
            commit.0 += 1;
            state.journal.insert(
                commit,
                StatedCommit {
                    epoch: commit,
                    schema: req.schema,
                    changes: vec![],
                },
            );
        }
        if !req.media.fields.is_empty() || !req.media.nodes.is_empty() {
            state.media.insert(commit, req.media);
        }
        state.dictionary.extend(req.texts);
        if let Some((id, bytes)) = descriptor {
            state.descriptors.entry(id).or_insert((commit, bytes));
        }
        for (id, proofs) in req.origins {
            state.origins.insert((id, commit), proofs);
        }
        if let Some(update) = req.checkpoint {
            state.checkpoints.insert(
                update.key.to_vec(),
                MemoryCheckpoint {
                    revision: update.revision,
                    value: update.value,
                },
            );
        }
        let receipt = ActionReceipt {
            commit,
            output: a.output,
        };
        state
            .memory_receipts
            .insert(a.key, (a.request_hash, receipt.clone()));
        Ok(receipt)
    }
    async fn check_stated_snapshot(&self, view: &SnapshotView) -> Result<()> {
        self.scoped(&view.branch)
    }
    async fn check_stated_snapshot_readonly(&self, view: &SnapshotView) -> Result<()> {
        self.scoped(&view.branch)
    }
    async fn next_stated_commit(
        &self,
        b: &BranchName,
        after: Option<CommitEpoch>,
        through: CommitEpoch,
    ) -> Result<Option<StatedCommit>> {
        self.scoped(b)?;
        Ok(self
            .state
            .lock()
            .unwrap()
            .journal
            .iter()
            .find(|(e, _)| **e <= through && after.is_none_or(|a| **e > a))
            .map(|(_, s)| s.clone()))
    }
    async fn entailed_checkpoint(
        &self,
        b: &BranchName,
        at: Option<CommitEpoch>,
    ) -> Result<Option<EntailedCheckpoint>> {
        self.scoped(b)?;
        Ok(self
            .state
            .lock()
            .unwrap()
            .inferred
            .range(..=at.unwrap_or(CommitEpoch(u64::MAX)))
            .next_back()
            .map(|(_, (c, _))| c.clone()))
    }
    async fn publish_entailed(
        &self,
        b: &BranchName,
        expected: Option<CommitEpoch>,
        c: EntailedCheckpoint,
        changes: Vec<FactChange>,
    ) -> Result<()> {
        self.scoped(b)?;
        let mut state = self.state.lock().unwrap();
        assert_eq!(state.inferred.last_key_value().map(|(e, _)| *e), expected);
        state.inferred.insert(c.epoch, (c, changes));
        Ok(())
    }
    async fn inferred_facts(&self, view: SnapshotView) -> Result<Vec<FactRecord>> {
        Ok(self
            .rows(&view)?
            .into_iter()
            .map(|r| r.fact)
            .filter(|f| f.handle.kind == FactKind::Inferred)
            .collect())
    }
    async fn apply_batch(&self, writes: WriteBatch, opts: WriteOptions) -> Result<CommitEpoch> {
        self.apply_multimodal(writes, MediaBatch::default(), opts)
            .await
    }
    async fn media_delta(&self, view: &SnapshotView, after: CommitEpoch) -> Result<MediaBatch> {
        self.scoped(&view.branch)?;
        let mut result = MediaBatch::default();
        let state = self.state.lock().unwrap();
        for (_, batch) in state.media.range((
            std::ops::Bound::Excluded(after),
            std::ops::Bound::Included(view.commit),
        )) {
            result.nodes.extend_from_slice(&batch.nodes);
            result.fields.extend_from_slice(&batch.fields);
        }
        Ok(result)
    }
    async fn apply_multimodal(
        &self,
        writes: WriteBatch,
        media: MediaBatch,
        opts: WriteOptions,
    ) -> Result<CommitEpoch> {
        self.scoped(&opts.branch)?;
        self.check_managed(&writes, None)?;
        let head = *self
            .state
            .lock()
            .unwrap()
            .journal
            .last_key_value()
            .unwrap()
            .0;
        if let Some(expected) = opts.expected_head
            && expected != head
        {
            return Err(Error::Conflict {
                expected,
                actual: head,
            });
        }
        self.validate(head, &writes).await?;
        let mut state = self.state.lock().unwrap();
        let epoch = Self::append(&mut state, writes, Some(head))?;
        state.media.insert(epoch, media);
        Ok(epoch)
    }
    async fn lookup_action_receipt(
        &self,
        key: &ActionReceiptKey,
        hash: [u8; 32],
    ) -> Result<Option<ActionReceipt>> {
        self.scoped(&key.branch)?;
        checked_receipt(&self.state.lock().unwrap(), key, hash)
    }
    async fn commit_action(&self, action: ActionCommit) -> Result<ActionReceipt> {
        self.check_managed(&action.writes, None)?;
        if let Some(receipt) = self
            .lookup_action_receipt(&action.key, action.request_hash)
            .await?
        {
            return Ok(receipt);
        }
        action.control.check()?;
        let violations = self.validate(action.expected_head, &action.writes).await;
        let mut state = self.state.lock().unwrap();
        if let Some(r) = checked_receipt(&state, &action.key, action.request_hash)? {
            return Ok(r);
        }
        let head = *state.journal.last_key_value().unwrap().0;
        if action.expected_head != head {
            return Err(Error::Conflict {
                expected: action.expected_head,
                actual: head,
            });
        }
        violations?;
        let spo = |f: &FactRecord| (f.subject, f.predicate, f.object);
        let mut proposed = BTreeMap::new();
        for edit in &action.writes.changes {
            if proposed
                .insert(edit.fact.handle.id, spo(&edit.fact))
                .is_some_and(|prior| prior != spo(&edit.fact))
            {
                return Err(Error::PermissionDenied);
            }
        }
        for edit in state
            .journal
            .values()
            .flat_map(|s| &s.changes)
            .chain(state.inferred.values().flat_map(|(_, changes)| changes))
        {
            action.control.check()?;
            if proposed.get(&edit.fact.handle.id).is_some_and(|triple| {
                edit.fact.handle.kind != FactKind::Stated || *triple != spo(&edit.fact)
            }) {
                return Err(Error::PermissionDenied);
            }
        }
        action.control.check()?;
        let commit = Self::append(&mut state, action.writes, Some(action.expected_head))?;
        let receipt = ActionReceipt {
            commit,
            output: action.output,
        };
        state
            .receipts
            .insert(action.key, (action.request_hash, receipt.clone()));
        Ok(receipt)
    }
    async fn scan_spo(&self, range: SpoRange, view: SnapshotView) -> Result<FactStream> {
        let bounds = (range.start.as_ref().map(spo), range.end.as_ref().map(spo));
        Ok(stream_rows(self.rows(&view)?.into_iter().filter(|r| {
            bounds.contains(&(
                r.fact.handle.kind as u8,
                r.fact.subject,
                r.fact.predicate,
                r.fact.object,
            ))
        })))
    }
    async fn scan_pos(&self, range: PosRange, view: SnapshotView) -> Result<FactStream> {
        let bounds = (range.start, range.end);
        Ok(stream_rows(self.rows(&view)?.into_iter().filter(|r| {
            r.fact.handle.kind == range.kind
                && r.fact.predicate == range.predicate
                && bounds.contains(&(r.fact.object, r.fact.subject))
        })))
    }
    async fn scan_osp(&self, range: OspRange, view: SnapshotView) -> Result<FactStream> {
        let bounds = (range.start, range.end);
        Ok(stream_rows(self.rows(&view)?.into_iter().filter(|r| {
            r.fact.handle.kind == range.kind
                && r.fact.object == range.object
                && bounds.contains(&(r.fact.subject, r.fact.predicate))
        })))
    }
    async fn read_property(
        &self,
        _: PropsRef,
        _: PredId,
        _: SnapshotView,
    ) -> Result<Option<Bytes>> {
        Ok(None)
    }
    async fn intern_text(&self, b: &BranchName, s: &str) -> Result<u64> {
        self.scoped(b)?;
        let mut state = self.state.lock().unwrap();
        if let Some((id, _)) = state.dictionary.iter().find(|(_, v)| *v == s) {
            return Ok(*id);
        }
        let id = (0..).find(|i| !state.dictionary.contains_key(i)).unwrap();
        state.dictionary.insert(id, s.into());
        Ok(id)
    }
    async fn resolve_text(&self, b: &BranchName, id: u64) -> Result<String> {
        self.scoped(b)?;
        self.state
            .lock()
            .unwrap()
            .dictionary
            .get(&id)
            .cloned()
            .ok_or_else(|| Error::NotFound {
                kind: "dictionary",
                key: id.to_string(),
            })
    }
    async fn lookup_text_id(&self, b: &BranchName, s: &str) -> Result<Option<u64>> {
        self.scoped(b)?;
        Ok(self
            .state
            .lock()
            .unwrap()
            .dictionary
            .iter()
            .find(|(_, v)| *v == s)
            .map(|(id, _)| *id))
    }
    async fn open_segment(&self, _: SegmentId) -> Result<Arc<UnifiedSegment>> {
        Err(Error::Unsupported {
            operation: "in-memory L0-only store",
        })
    }
    async fn l0_delta_overlay(&self, snapshot: SnapshotView) -> Result<Arc<DeltaAdjacencyView>> {
        let changes = self
            .rows(&snapshot)?
            .into_iter()
            .filter_map(|r| {
                let f = r.fact;
                let object = NodeId::from_be_bytes(f.object.as_bytes().try_into().ok()?).ok()?;
                Some(EdgeDelta {
                    kind: ChangeKind::Insert,
                    subject: f.subject,
                    predicate: f.predicate,
                    object,
                    handle: f.handle,
                    valid: f.valid,
                    confidence: f.confidence,
                    props_ref: f.props_ref,
                })
            })
            .collect();
        Ok(Arc::new(DeltaAdjacencyView { snapshot, changes }))
    }
}
