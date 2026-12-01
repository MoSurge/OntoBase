use std::sync::Arc;

use ontobase_id::Value;
use ontobase_traits::*;

use crate::{
    LocalStorage, Published, action, check_head, invalid, missing, overlay::Overlay, persist, props,
};

/// A shape result is relative to its pinned graph. Other failures are final
/// even if an unrelated writer has moved the branch meanwhile.
fn shape_result(result: Result<()>) -> Result<Option<Error>> {
    match result {
        Ok(()) => Ok(None),
        Err(error @ Error::ConstraintViolations { .. }) => Ok(Some(error)),
        Err(error) => Err(error),
    }
}

fn accept_candidate(
    validated: CommitEpoch,
    actual: CommitEpoch,
    expected: Option<CommitEpoch>,
    violation: Option<Error>,
    retries: &mut u32,
    max_retries: u32,
) -> Result<bool> {
    if let Some(expected) = expected {
        check_head(expected, actual)?;
    }
    if validated == actual {
        return violation.map_or(Ok(true), Err);
    }
    if *retries == max_retries {
        return Err(Error::Conflict {
            expected: validated,
            actual,
        });
    }
    *retries += 1;
    Ok(false)
}

#[async_trait]
impl StorageBackend for LocalStorage {
    async fn check_stated_snapshot_readonly(&self, view: &SnapshotView) -> Result<()> {
        self.check_complete_stated(view, false)
    }
    async fn check_stated_snapshot(&self, view: &SnapshotView) -> Result<()> {
        self.check_complete_stated(view, true)
    }
    async fn next_stated_commit(
        &self,
        branch: &BranchName,
        after: Option<CommitEpoch>,
        through: CommitEpoch,
    ) -> Result<Option<StatedCommit>> {
        self.read_stated_commit(branch, after, through)
    }
    async fn entailed_checkpoint(
        &self,
        branch: &BranchName,
        at: Option<CommitEpoch>,
    ) -> Result<Option<EntailedCheckpoint>> {
        self.read_entailed_checkpoint(branch, at)
    }
    async fn publish_entailed(
        &self,
        branch: &BranchName,
        expected: Option<CommitEpoch>,
        checkpoint: EntailedCheckpoint,
        changes: Vec<FactChange>,
    ) -> Result<()> {
        self.commit_entailed(branch, expected, checkpoint, &changes)
    }
    async fn inferred_facts(&self, view: SnapshotView) -> Result<Vec<FactRecord>> {
        self.read_inferred(&view)
    }
    async fn compact(
        &self,
        branch: &BranchName,
        options: CompactionOptions,
    ) -> Result<CompactionReport> {
        LocalStorage::compact(self, branch, options).await
    }
    async fn apply_batch(&self, writes: WriteBatch, opts: WriteOptions) -> Result<CommitEpoch> {
        self.apply_multimodal(writes, MediaBatch::default(), opts)
            .await
    }

    async fn lookup_action_receipt(
        &self,
        key: &ActionReceiptKey,
        request_hash: [u8; 32],
    ) -> Result<Option<ActionReceipt>> {
        let key = action::receipt_key(&self.branch(&key.branch)?.scope, key)?;
        let _guard = self.writer()?;
        action::lookup(&self.action_receipts, &key, &request_hash)
    }

    async fn commit_action(&self, action: ActionCommit) -> Result<ActionReceipt> {
        let branch = self.branch(&action.key.branch)?;
        let pending = action::PendingReceipt {
            key: action::receipt_key(&branch.scope, &action.key)?,
            request_hash: action.request_hash,
            output: action.output,
            control: action.control,
        };
        self.write_checked(
            action.writes,
            MediaBatch::default(),
            WriteOptions {
                branch: action.key.branch,
                expected_head: Some(action.expected_head),
            },
            Some(pending),
        )
        .await
    }

    async fn apply_multimodal(
        &self,
        writes: WriteBatch,
        media: MediaBatch,
        opts: WriteOptions,
    ) -> Result<CommitEpoch> {
        Ok(self.write_checked(writes, media, opts, None).await?.commit)
    }

    async fn media_delta(
        &self,
        view: &SnapshotView,
        checkpoint: CommitEpoch,
    ) -> Result<MediaBatch> {
        self.read_media_delta(&view.branch, checkpoint, view.commit)
    }

    async fn node_liveness(
        &self,
        view: &SnapshotView,
        checkpoint: CommitEpoch,
    ) -> Result<std::collections::BTreeMap<NodeId, bool>> {
        self.read_liveness(&view.branch, checkpoint, view.commit)
    }

    async fn scan_spo(&self, range: SpoRange, snapshot: SnapshotView) -> Result<FactStream> {
        let (branch, _) = self.pin(&snapshot.branch, snapshot.commit)?;
        self.indexes
            .scan_spo(&self.db.snapshot(), &branch.scope, range, &snapshot)
    }
    async fn scan_pos(&self, range: PosRange, snapshot: SnapshotView) -> Result<FactStream> {
        let (branch, _) = self.pin(&snapshot.branch, snapshot.commit)?;
        if !self.pos.contains(&range.predicate) {
            return Err(Error::PosIndexDisabled {
                predicate: range.predicate,
            });
        }
        self.indexes
            .scan_pos(&self.db.snapshot(), &branch.scope, range, &snapshot)
    }
    async fn scan_osp(&self, range: OspRange, snapshot: SnapshotView) -> Result<FactStream> {
        let (branch, _) = self.pin(&snapshot.branch, snapshot.commit)?;
        self.indexes
            .scan_osp(&self.db.snapshot(), &branch.scope, range, &snapshot)
    }

    async fn read_property(
        &self,
        reference: PropsRef,
        field: PredId,
        snapshot: SnapshotView,
    ) -> Result<Option<Bytes>> {
        let (branch, _) = self.pin(&snapshot.branch, snapshot.commit)?;
        props::read(
            &self.properties,
            &branch.scope,
            reference,
            field,
            snapshot.commit,
        )
    }
    async fn intern_text(&self, name: &BranchName, text: &str) -> Result<u64> {
        let _guard = self.writer()?;
        self.dictionary
            .intern(&self.db, &self.branch(name)?.scope, text)
    }
    async fn intern_texts(&self, name: &BranchName, texts: &[&str]) -> Result<Vec<u64>> {
        let _guard = self.writer()?;
        self.dictionary
            .intern_many(&self.db, &self.branch(name)?.scope, texts)
    }
    async fn resolve_text(&self, name: &BranchName, id: u64) -> Result<String> {
        self.dictionary.resolve(&self.branch(name)?.scope, id)
    }
    async fn lookup_text_id(&self, name: &BranchName, text: &str) -> Result<Option<u64>> {
        self.dictionary.lookup(&self.branch(name)?.scope, text)
    }
    async fn open_segment(&self, id: SegmentId) -> Result<Arc<UnifiedSegment>> {
        self.segments.open(id).map(Arc::new)
    }
    async fn import_segment(&self, segment: &UnifiedSegment) -> Result<()> {
        self.segments.install(&self.db, segment, false)
    }
    async fn l0_delta_overlay(&self, snapshot: SnapshotView) -> Result<Arc<DeltaAdjacencyView>> {
        let (branch, head) = self.pin(&snapshot.branch, snapshot.commit)?;
        let state = if snapshot.commit == head.state.commit {
            head.state.clone()
        } else {
            crate::manifest::at(
                &self.history,
                &branch.scope,
                &snapshot.branch,
                snapshot.commit,
            )?
        };
        let checkpoint = state.segment_checkpoint;
        if checkpoint == head.overlay.checkpoint {
            return head.overlay.view(snapshot, &state.segments, &self.segments);
        }
        let historic = Overlay::recover(
            &self.indexes,
            &self.db.snapshot(),
            &branch.scope,
            checkpoint,
            snapshot.commit,
        )?;
        historic.view(snapshot, &state.segments, &self.segments)
    }
}

impl LocalStorage {
    async fn write_checked(
        &self,
        writes: WriteBatch,
        media: MediaBatch,
        opts: WriteOptions,
        receipt: Option<action::PendingReceipt>,
    ) -> Result<ActionReceipt> {
        let branch = self.branch(&opts.branch)?;
        let mut base = branch.published.load_full();
        if let Some(action) = &receipt {
            let _clock = self.writer()?;
            if let Some(saved) =
                action::lookup(&self.action_receipts, &action.key, &action.request_hash)?
            {
                return Ok(saved);
            }
            action.control.check()?;
        }
        if writes
            .changes
            .iter()
            .any(|change| change.fact.handle.kind != FactKind::Stated)
            || media
                .fields
                .iter()
                .any(|field| field.fact.handle.kind != FactKind::Stated)
        {
            return Err(invalid("fact kind", "assertions require a stated fact"));
        }
        let mut encoded = crate::journal::encode_facts(opts.branch.tenant, &writes.changes)?;
        let media_bytes = crate::journal::encode_media(opts.branch.tenant, &media)?;
        if !media.nodes.is_empty() || !media.fields.is_empty() {
            encoded[0] = 2;
        }
        let mut retries = 0;
        let (mut clock, base) = loop {
            if let Some(expected) = opts.expected_head {
                check_head(expected, base.state.commit)?;
            }
            let violation = shape_result(self.validate_candidate(&base.state, &writes).await)?;
            let clock = self.writer()?;
            if let Some(action) = &receipt
                && let Some(saved) =
                    action::lookup(&self.action_receipts, &action.key, &action.request_hash)?
            {
                return Ok(saved);
            }
            let actual = branch.published.load().state.commit;
            if accept_candidate(
                base.state.commit,
                actual,
                opts.expected_head,
                violation,
                &mut retries,
                self.options.max_shacl_retries,
            )? {
                break (clock, base);
            }
            base = branch.published.load_full();
        };
        if let Some(action) = &receipt
            && writes.changes.is_empty()
            && writes.properties.is_empty()
        {
            let mut batch = self.batch();
            action.stage(&self.action_receipts, &mut batch, base.state.commit)?;
            action.control.check()?;
            persist(batch)?;
            return Ok(ActionReceipt {
                commit: base.state.commit,
                output: action.output.clone(),
            });
        }
        let commit = CommitEpoch(
            clock
                .epoch
                .checked_add(1)
                .ok_or_else(|| invalid("commit", "epoch exhausted"))?,
        );
        let mut batch = self.batch();
        if let Some(action) = &receipt {
            self.check_action_ids(&base.state, &branch.scope, &writes, &action.control)?;
        }
        for row in writes
            .changes
            .iter()
            .map(|edit| &edit.fact)
            .chain(media.fields.iter().map(|field| &field.fact))
        {
            action::stage_identity(&self.action_ids, &mut batch, &branch.scope, row);
        }
        self.stage_specs(
            &mut batch,
            &branch.scope,
            media.fields.iter().filter_map(|f| {
                let FieldFormat::Dense {
                    dim,
                    bit_width,
                    metric,
                } = f.format
                else {
                    return None;
                };
                Some(ontobase_segment::vector::VectorSpec {
                    predicate: f.fact.predicate,
                    model_id: f.model_id,
                    dim,
                    bit_width,
                    metric,
                })
            }),
        )?;
        props::stage(&self.properties, &mut batch, &branch.scope, commit, &writes)?;
        for change in &writes.changes {
            let f = &change.fact;
            if let Value::DictRef(id) = f
                .object
                .decode(None)
                .map_err(|e| invalid("object", e.to_string()))?
                && !self.dictionary.contains(&branch.scope, id)?
            {
                return Err(missing("dictionary row", id.to_string()));
            }
            self.indexes.write(
                &mut batch,
                &branch.scope,
                commit,
                change,
                self.pos.contains(&f.predicate),
            )?;
        }
        let pending = base.overlay.prepare(
            &self.indexes,
            &self.db.snapshot(),
            &branch.scope,
            &writes.changes,
        )?;
        let state = SemanticSnapshot {
            commit,
            ..base.state.clone()
        };
        self.stage_manifest_delta(&mut batch, &branch.scope, &state, &encoded)?;
        if !media.nodes.is_empty() || !media.fields.is_empty() {
            batch.insert(
                &self.media_journal,
                crate::manifest::history_key(&branch.scope, commit),
                media_bytes,
            );
        }
        if let Some(action) = &receipt {
            action.stage(&self.action_receipts, &mut batch, commit)?;
            action.control.check()?;
        }
        #[cfg(test)]
        crate::recovery_tests::crash_at("before");
        persist(batch)?;
        #[cfg(test)]
        crate::recovery_tests::crash_at("after");
        base.overlay.publish(commit, pending);
        branch.published.store(Arc::new(Published {
            state,
            overlay: base.overlay.clone(),
        }));
        clock.epoch = commit.0;
        Ok(ActionReceipt {
            commit,
            output: receipt.map(|r| r.output).unwrap_or_default(),
        })
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;
    #[test]
    fn retry_only_head_races_and_stop_at_configured_bound() {
        let max = crate::LocalStorageOptions::default().max_shacl_retries;
        assert_eq!(max, 8);
        let shape = || {
            Some(Error::ConstraintViolations {
                violations: Vec::new(),
            })
        };
        let prior = CommitEpoch(1);
        let next = CommitEpoch(2);
        let mut retries = 0;
        for i in 0..max {
            assert!(!accept_candidate(prior, next, None, shape(), &mut retries, max).unwrap());
            assert_eq!(retries, i + 1);
        }
        assert!(matches!(
            accept_candidate(prior, next, None, None, &mut retries, max),
            Err(Error::Conflict { .. })
        ));
        assert!(matches!(
            accept_candidate(prior, prior, None, shape(), &mut 0, max),
            Err(Error::ConstraintViolations { .. })
        ));
        assert!(matches!(
            accept_candidate(prior, next, None, shape(), &mut 0, 0),
            Err(Error::Conflict { .. })
        ));
        assert!(matches!(
            accept_candidate(prior, next, Some(prior), None, &mut 0, max),
            Err(Error::Conflict { .. })
        ));
        assert!(shape_result(Err(Error::PermissionDenied)).is_err());
        assert!(shape_result(Err(crate::corrupt("bad checksum"))).is_err());
        assert!(shape_result(Err(invalid("budget", "iteration bound"))).is_err());
    }
}
