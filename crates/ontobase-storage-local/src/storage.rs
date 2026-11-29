use std::sync::Arc;

use ontobase_id::Value;
use ontobase_traits::*;

use crate::{
    LocalStorage, Published, check_head, invalid, missing, overlay::Overlay, persist, props,
};

#[async_trait]
impl StorageBackend for LocalStorage {
    async fn apply_batch(&self, writes: WriteBatch, opts: WriteOptions) -> Result<CommitEpoch> {
        let branch = self.branch(&opts.branch)?;
        let (mut clock, base) = loop {
            let base = branch.published.load_full();
            if let Some(expected) = opts.expected_head {
                check_head(expected, base.state.commit)?;
            }
            let result = self.validate_candidate(&base.state, &writes).await;
            let clock = self.writer()?;
            let actual = branch.published.load().state.commit;
            if actual == base.state.commit {
                result?;
                break (clock, base);
            }
            if let Some(expected) = opts.expected_head {
                check_head(expected, actual)?;
            }
        };
        let commit = CommitEpoch(
            clock
                .epoch
                .checked_add(1)
                .ok_or_else(|| invalid("commit", "epoch exhausted"))?,
        );
        let mut batch = self.batch();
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
        self.stage_manifest(&mut batch, &branch.scope, &state)?;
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
        Ok(commit)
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
        let checkpoint = if snapshot.commit == head.state.commit {
            head.state.segment_checkpoint
        } else {
            crate::manifest::at(
                &self.history,
                &branch.scope,
                &snapshot.branch,
                snapshot.commit,
            )?
            .segment_checkpoint
        };
        if checkpoint == head.overlay.checkpoint {
            return Ok(head.overlay.view(snapshot));
        }
        let historic = Overlay::recover(
            &self.indexes,
            &self.db.snapshot(),
            &branch.scope,
            checkpoint,
            snapshot.commit,
        )?;
        Ok(historic.view(snapshot))
    }
}
