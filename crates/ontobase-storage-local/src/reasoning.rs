//! Branch-local reasoning publications. Source history is immutable. Inference
//! versions and the recovery checkpoint share a single WAL batch, independently
//! of the Stated commit allocator and the ordinary graph/field read paths.
use std::ops::Bound::{Excluded, Included};

use fjall::{Readable, Snapshot};
use ontobase_segment::witness::{Cursor, read_fact, write_fact};
use ontobase_traits::*;

use crate::{LocalStorage, backend, check_value_size, corrupt, invalid, manifest, persist};

fn checkpoint_key(scope: &[u8; 10], epoch: CommitEpoch) -> Vec<u8> {
    [scope.as_slice(), b"C", &epoch.0.to_be_bytes()].concat()
}

fn row_key(scope: &[u8; 10], fact: &FactRecord, epoch: CommitEpoch) -> Vec<u8> {
    [
        scope.as_slice(),
        b"I",
        &fact.handle.id.to_be_bytes(),
        &fact.valid.start().0.to_be_bytes(),
        &(!epoch.0).to_be_bytes(),
    ]
    .concat()
}

impl LocalStorage {
    pub(crate) fn check_complete_stated(
        &self,
        view: &SnapshotView,
        cache_certificate: bool,
    ) -> Result<()> {
        let (branch, _) = self.pin(&view.branch, view.commit)?;
        let mut db = self.db.snapshot();
        let marker = |tag: u8| [branch.scope.as_slice(), &[tag]].concat();
        let certified = db
            .get(&self.inference, marker(b'S'))
            .map_err(|e| backend("read source baseline", e))?;
        match certified.as_deref() {
            None if !cache_certificate => {
                if self
                    .legacy_coverage(&db, &branch.scope, &view.branch, view.commit)?
                    .is_some()
                {
                    return Err(Error::Unsupported {
                        operation: "stated scan with external segments or lake data",
                    });
                }
            }
            None => {
                self.certify_legacy_stated(&branch, &view.branch)?;
                db = self.db.snapshot();
            }
            Some([1]) => {}
            Some(_) => return Err(corrupt("invalid source baseline certificate")),
        }
        if let Some(raw) = db
            .get(&self.inference, marker(b'U'))
            .map_err(|e| backend("check source coverage", e))?
        {
            let first_uncertified = u64::from_be_bytes(crate::record::fixed(&raw)?);
            if view.commit.0 >= first_uncertified {
                return Err(Error::Unsupported {
                    operation: "stated scan with external segments or lake data",
                });
            }
        }
        Ok(())
    }

    /// Before Sprint 5 branches lacked the hot-scan certificate. A retained
    /// manifest chain from genesis proves pure-hot coverage without reading
    /// any fact payload. Only a certified compaction can change segment IDs
    /// without introducing/removing Stated rows outside the hot indexes.
    fn legacy_coverage(
        &self,
        db: &Snapshot,
        scope: &[u8; 10],
        name: &BranchName,
        head: CommitEpoch,
    ) -> Result<Option<u64>> {
        let range =
            manifest::history_key(scope, CommitEpoch(0))..=manifest::history_key(scope, head);
        let mut previous = None;
        let mut segments = std::sync::Arc::from([]);
        let mut first_uncovered = None;
        for row in db.range(&self.history, range) {
            let (key, bytes) = row
                .into_inner()
                .map_err(|e| backend("certify legacy source history", e))?;
            let epoch = CommitEpoch(u64::from_be_bytes(crate::record::fixed(&key[10..])?));
            if previous.is_none() && epoch != CommitEpoch(0) {
                return Err(Error::Unsupported {
                    operation: "missing legacy source baseline",
                });
            }
            previous = Some(epoch);
            let state = manifest::decode(name, epoch, &bytes)?;
            let external = state.segments != segments
                && db
                    .get(&self.journal, &key)
                    .map_err(|e| backend("check legacy segment transition", e))?
                    .as_deref()
                    != Some(crate::journal::COMPACTION);
            if external
                || matches!(state.lake.as_ref(),Some(ids) if !self.archive_binding(scope,ids)?)
            {
                first_uncovered = Some(epoch.0);
                break;
            }
            segments = state.segments;
        }
        if first_uncovered.is_none() && previous != Some(head) {
            return Err(corrupt("legacy source history lacks pinned head"));
        }
        Ok(first_uncovered)
    }

    fn certify_legacy_stated(&self, branch: &crate::Branch, name: &BranchName) -> Result<()> {
        let scope = &branch.scope;
        let head = branch.published.load().state.commit;
        let db = self.db.snapshot();
        let first_uncovered = self.legacy_coverage(&db, scope, name, head)?;
        // New commits concurrently track every external manifest change. Merge
        // the older limit under the writer lock so a racing import stays visible.
        let _guard = self.writer()?;
        branch.ensure_live()?;
        let mut batch = self.batch();
        if let Some(first) = first_uncovered {
            let key = [scope.as_slice(), b"U"].concat();
            let existing = self
                .inference
                .get(&key)
                .map_err(|e| backend("read source coverage", e))?;
            let bound = existing
                .map(|v| crate::record::fixed(&v).map(u64::from_be_bytes))
                .transpose()?
                .unwrap_or(first)
                .min(first);
            batch.insert(&self.inference, key, bound.to_be_bytes().as_slice());
        }
        batch.insert(
            &self.inference,
            [scope.as_slice(), b"S"].concat(),
            [1u8].as_slice(),
        );
        persist(batch)
    }

    pub(crate) fn read_stated_commit(
        &self,
        name: &BranchName,
        after: Option<CommitEpoch>,
        through: CommitEpoch,
    ) -> Result<Option<StatedCommit>> {
        self.read_rdf_stated_commit(name, after, through)?
            .map(|source| {
                if !source.members.is_empty() {
                    Err(Error::Unsupported {
                        operation: "RDF-aware source journal required",
                    })
                } else {
                    Ok(source.native)
                }
            })
            .transpose()
    }

    pub(crate) fn read_rdf_stated_commit(
        &self,
        name: &BranchName,
        after: Option<CommitEpoch>,
        through: CommitEpoch,
    ) -> Result<Option<RdfStatedCommit>> {
        let (branch, _) = self.pin(name, through)?;
        if after.is_some_and(|e| e > through) {
            return Err(invalid("source cursor", "beyond requested snapshot"));
        }
        let lower = match after {
            Some(epoch) => Excluded(manifest::history_key(&branch.scope, epoch)),
            None => Included(manifest::history_key(&branch.scope, CommitEpoch(0))),
        };
        let upper = Included(manifest::history_key(&branch.scope, through));
        let Some(entry) = self.history.range((lower, upper)).next() else {
            return Ok(None);
        };
        let (key, bytes) = entry
            .into_inner()
            .map_err(|e| backend("read source manifest", e))?;
        let epoch = CommitEpoch(u64::from_be_bytes(crate::record::fixed(&key[10..])?));
        if after.is_none() && epoch != CommitEpoch(0) {
            return Err(corrupt("source history lacks its genesis transaction"));
        }
        let state = manifest::decode(name, epoch, &bytes)?;
        let journal = self
            .journal
            .get(&key)
            .map_err(|e| backend("read source journal", e))?;
        let Some(journal) = journal else {
            if bytes.first() == Some(&1) {
                return Err(Error::Unsupported {
                    operation: "legacy source history without fact journal",
                });
            }
            return Err(corrupt("missing committed fact journal"));
        };
        let mut cursor = Cursor(&journal);
        let format = cursor.array::<1>()?;
        if !matches!(format, [1..=4]) || (matches!(format, [3] | [4]) && !cursor.0.is_empty()) {
            return Err(corrupt(
                "invalid source journal version or compaction payload",
            ));
        }
        // A segment import can introduce or remove facts with no change in
        // the hot SPO index. Older uncertified rewrites fail closed as well.
        if matches!(state.lake.as_ref(),Some(ids) if !self.archive_binding(&branch.scope,ids)?) {
            return Err(Error::Unsupported {
                operation: "lake-backed reasoning source",
            });
        }
        if format != [3] {
            let previous = epoch
                .0
                .checked_sub(1)
                .map(|prior| manifest::at(&self.history, &branch.scope, name, CommitEpoch(prior)))
                .transpose()?;
            let prior_segments = previous.as_ref().map_or(&[][..], |s| s.segments.as_ref());
            if prior_segments != state.segments.as_ref() {
                return Err(Error::Unsupported {
                    operation: "imported or uncertified reasoning source",
                });
            }
        }
        let mut changes = Vec::new();
        while !cursor.0.is_empty() {
            let change = read_fact(&mut cursor, name.tenant)?;
            if change.fact.handle.kind == FactKind::Stated {
                changes.push(change);
            }
        }
        let members = if format == [4] {
            let raw = self
                .rdf_journal
                .get(&key)
                .map_err(|e| backend("read RDF source", e))?
                .ok_or_else(|| corrupt("missing RDF source journal"))?;
            crate::rdf::decode_journal(name.tenant, &raw)?
        } else {
            Vec::new()
        };
        Ok(Some(RdfStatedCommit {
            native: StatedCommit {
                epoch,
                schema: state.schema,
                changes,
            },
            members,
        }))
    }

    fn checkpoint_at(
        &self,
        instant: &Snapshot,
        scope: &[u8; 10],
        at: CommitEpoch,
    ) -> Result<Option<EntailedCheckpoint>> {
        let bounds = checkpoint_key(scope, CommitEpoch(0))..=checkpoint_key(scope, at);
        let Some(entry) = instant.range(&self.inference, bounds).next_back() else {
            return Ok(None);
        };
        let (key, value) = entry
            .into_inner()
            .map_err(|e| backend("read inference checkpoint", e))?;
        let epoch = CommitEpoch(u64::from_be_bytes(crate::record::fixed(&key[11..])?));
        let mut cursor = Cursor(&value);
        if cursor.array::<1>()? != [1] {
            return Err(corrupt("unknown inference checkpoint version"));
        }
        let schema = SchemaEpoch(u64::from_be_bytes(cursor.array()?));
        let rules = cursor.array()?;
        cursor.take(32)?; // digest of predecessor and exact fact delta for idempotence
        let offset = value.len() - cursor.0.len();
        Ok(Some(EntailedCheckpoint {
            epoch,
            schema,
            rules,
            recovery: Bytes::from_owner(value).slice(offset..),
        }))
    }

    pub(crate) fn read_entailed_checkpoint(
        &self,
        name: &BranchName,
        at: Option<CommitEpoch>,
    ) -> Result<Option<EntailedCheckpoint>> {
        let branch = self.branch(name)?;
        let head = branch.published.load().state.commit;
        let at = at.unwrap_or(head);
        if at > head {
            return Err(invalid("commit", "snapshot exceeds the branch head"));
        }
        self.checkpoint_at(&self.db.snapshot(), &branch.scope, at)
    }

    pub(crate) fn commit_entailed(
        &self,
        name: &BranchName,
        expected: Option<CommitEpoch>,
        checkpoint: EntailedCheckpoint,
        changes: &[FactChange],
    ) -> Result<()> {
        let (branch, _) = self.pin(name, checkpoint.epoch)?;
        branch.ensure_live()?;
        let mut digest = blake3::Hasher::new();
        if let Some(prior) = expected {
            digest.update(&[1]);
            digest.update(&prior.0.to_be_bytes());
        } else {
            digest.update(&[0]);
        }
        let mut batch = self.batch();
        for change in changes {
            let fact = &change.fact;
            if fact.handle.kind != FactKind::Inferred {
                return Err(invalid(
                    "fact kind",
                    "reasoning publication requires inferred facts",
                ));
            }
            let mut value = Vec::new();
            write_fact(&mut value, name.tenant, fact, change.kind)?;
            check_value_size("inference fact", value.len())?;
            digest.update(&value);
            batch.insert(
                &self.inference,
                row_key(&branch.scope, fact, checkpoint.epoch),
                value,
            );
        }
        let mut value = vec![1];
        value.extend(checkpoint.schema.0.to_be_bytes());
        value.extend(checkpoint.rules);
        value.extend(digest.finalize().as_bytes());
        value.extend_from_slice(&checkpoint.recovery);
        check_value_size("inference checkpoint", value.len())?;
        let key = checkpoint_key(&branch.scope, checkpoint.epoch);
        // The initial publication may bootstrap from a complete replay through
        // a nominated epoch. Check source coverage for every real transaction.
        // Subsequent publications must advance exactly one branch transaction.
        let mut cursor = expected;
        loop {
            let source = self
                .read_rdf_stated_commit(name, cursor, checkpoint.epoch)?
                .ok_or_else(|| invalid("source epoch", "not an unpublished branch commit"))?;
            if source.native.epoch == checkpoint.epoch {
                if source.native.schema != checkpoint.schema {
                    return Err(invalid(
                        "reasoning program",
                        "schema does not match source manifest",
                    ));
                }
                break;
            }
            if expected.is_some() {
                return Err(invalid("source epoch", "cannot skip a branch commit"));
            }
            cursor = Some(source.native.epoch);
        }
        let _guard = self.writer()?;
        branch.ensure_live()?;
        let instant = self.db.snapshot();
        if let Some(stored) = instant
            .get(&self.inference, &key)
            .map_err(|e| backend("verify inference retry", e))?
        {
            return if stored.as_ref() == value {
                Ok(())
            } else {
                Err(invalid(
                    "reasoning publication",
                    "conflicting replay at an immutable source epoch",
                ))
            };
        }
        let prior = self.checkpoint_at(&instant, &branch.scope, CommitEpoch(u64::MAX))?;
        if prior.as_ref().map(|p| p.epoch) != expected {
            return Err(Error::Conflict {
                expected: expected.unwrap_or(CommitEpoch(0)),
                actual: prior.as_ref().map_or(CommitEpoch(0), |p| p.epoch),
            });
        }
        if prior
            .as_ref()
            .is_some_and(|p| p.schema != checkpoint.schema || p.rules != checkpoint.rules)
        {
            return Err(invalid(
                "reasoning program",
                "schema or rules changed across checkpoints",
            ));
        }
        batch.insert(&self.inference, key, value);
        #[cfg(test)]
        crate::recovery_tests::crash_at("before-entailed");
        persist(batch)?;
        #[cfg(test)]
        crate::recovery_tests::crash_at("after-entailed");
        Ok(())
    }

    pub(crate) fn read_inferred(&self, view: &SnapshotView) -> Result<Vec<FactRecord>> {
        let (branch, _) = self.pin(&view.branch, view.commit)?;
        let source = manifest::at(&self.history, &branch.scope, &view.branch, view.commit)?;
        let instant = self.db.snapshot();
        let available = self
            .checkpoint_at(&instant, &branch.scope, source.commit)?
            .map(|cp| cp.epoch);
        if available != Some(source.commit) {
            return Err(Error::NotEntailed {
                requested: source.commit,
                available,
            });
        }
        let prefix = [branch.scope.as_slice(), b"I"].concat();
        let mut previous = None;
        let mut rows = Vec::new();
        for entry in instant.prefix(&self.inference, prefix) {
            let (key, value) = entry
                .into_inner()
                .map_err(|e| backend("read inferred fact", e))?;
            let mut key_fields = Cursor(&key[11..]);
            let slot = key_fields.array::<16>()?;
            let epoch = CommitEpoch(!u64::from_be_bytes(key_fields.array()?));
            if !key_fields.0.is_empty() {
                return Err(corrupt("invalid inference row key"));
            }
            if epoch > source.commit || previous == Some(slot) {
                continue;
            }
            previous = Some(slot);
            let mut input = Cursor(&value);
            let change = read_fact(&mut input, view.branch.tenant)?;
            let f = change.fact;
            if !input.0.is_empty()
                || f.handle.kind != FactKind::Inferred
                || f.handle.id.to_be_bytes() != slot[..8]
                || f.valid.start().0.to_be_bytes() != slot[8..]
            {
                return Err(corrupt("inferred row identity mismatch"));
            }
            if change.kind == ChangeKind::Insert
                && view.valid_at.is_none_or(|at| {
                    f.valid.start() <= at && f.valid.end().is_none_or(|end| at < end)
                })
            {
                rows.push(f);
            }
        }
        Ok(rows)
    }
}
