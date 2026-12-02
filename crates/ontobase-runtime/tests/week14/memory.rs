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
    dictionary: Vec<String>,
}
pub(super) struct Memory {
    branch: BranchName,
    ontology: Bytes,
    model: CompiledOntology,
    state: Mutex<State>,
}

impl Memory {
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
impl StorageBackend for Memory {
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
        if let Some(i) = state.dictionary.iter().position(|v| v == s) {
            return Ok(i as u64);
        }
        let i = state.dictionary.len();
        state.dictionary.push(s.into());
        Ok(i as u64)
    }
    async fn resolve_text(&self, b: &BranchName, id: u64) -> Result<String> {
        self.scoped(b)?;
        self.state
            .lock()
            .unwrap()
            .dictionary
            .get(id as usize)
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
            .position(|v| v == s)
            .map(|i| i as u64))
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
