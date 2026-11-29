use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound::{Excluded, Included},
    sync::Arc,
};

use crossbeam_skiplist::SkipMap;
use ontobase_id::Value;
use ontobase_traits::*;

use crate::index::Indexes;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct EdgeKey {
    kind: u8,
    subject: NodeId,
    predicate: PredId,
    object: NodeId,
    start: TimestampNs,
}

#[derive(Clone, PartialEq, Eq)]
struct Revision {
    handle: FactHandle,
    valid: ValidInterval,
    kind: ChangeKind,
    confidence: Confidence,
    props_ref: Option<PropsRef>,
}

impl EdgeKey {
    fn split(change: &FactChange) -> Option<(Self, Revision)> {
        let f = &change.fact;
        let Ok(Value::Node(object)) = f.object.decode(None) else {
            return None;
        };
        Some((
            Self {
                kind: f.handle.kind as u8,
                subject: f.subject,
                predicate: f.predicate,
                object,
                start: f.valid.start(),
            },
            Revision {
                confidence: f.confidence,
                props_ref: f.props_ref,
                handle: f.handle.clone(),
                valid: f.valid,
                kind: change.kind,
            },
        ))
    }

    fn spo(self) -> SpoKey {
        SpoKey {
            kind: if self.kind == FactKind::Stated as u8 {
                FactKind::Stated
            } else {
                FactKind::Inferred
            },
            subject: self.subject,
            predicate: self.predicate,
            object: EncodedValue::node(self.object),
        }
    }

    fn delta(self, revision: &Revision, kind: ChangeKind) -> EdgeDelta {
        EdgeDelta {
            kind,
            subject: self.subject,
            predicate: self.predicate,
            object: self.object,
            handle: revision.handle.clone(),
            valid: revision.valid,
            confidence: revision.confidence,
            props_ref: revision.props_ref,
        }
    }
}

// Only the first mutation of an interval after sealing needs its baseline.
pub(crate) struct Pending(Vec<(EdgeKey, Revision, Option<Revision>)>);

pub(crate) struct Overlay {
    pub(crate) checkpoint: CommitEpoch,
    versions: SkipMap<(EdgeKey, CommitEpoch), Revision>,
    commits: SkipMap<CommitEpoch, Vec<EdgeKey>>,
}

impl Overlay {
    pub(crate) fn new(checkpoint: CommitEpoch) -> Self {
        Self {
            checkpoint,
            versions: SkipMap::new(),
            commits: SkipMap::new(),
        }
    }

    pub(crate) fn prepare(
        &self,
        indexes: &Indexes,
        instant: &fjall::Snapshot,
        scope: &[u8; 10],
        changes: &[FactChange],
    ) -> Result<Pending> {
        let mut pending = Vec::new();
        for (key, revision) in changes.iter().filter_map(EdgeKey::split) {
            let known = self
                .versions
                .range((key, CommitEpoch(0))..=(key, CommitEpoch(u64::MAX)))
                .next()
                .is_some();
            let baseline = if !known && self.checkpoint.0 != 0 {
                indexes
                    .at_start(instant, scope, &key.spo(), key.start, self.checkpoint)?
                    .and_then(|(_, change)| EdgeKey::split(&change).map(|(_, rev)| rev))
            } else {
                None
            };
            pending.push((key, revision, baseline));
        }
        Ok(Pending(pending))
    }

    pub(crate) fn publish(&self, epoch: CommitEpoch, pending: Pending) {
        let mut keys = Vec::with_capacity(pending.0.len());
        for (key, revision, baseline) in pending.0 {
            if let Some(base) = baseline {
                self.versions.insert((key, self.checkpoint), base);
            }
            self.versions.insert((key, epoch), revision);
            keys.push(key);
        }
        if !keys.is_empty() {
            self.commits.insert(epoch, keys);
        }
    }

    pub(crate) fn recover(
        indexes: &Indexes,
        instant: &fjall::Snapshot,
        scope: &[u8; 10],
        checkpoint: CommitEpoch,
        head: CommitEpoch,
    ) -> Result<Self> {
        let overlay = Self::new(checkpoint);
        if checkpoint == head {
            return Ok(overlay);
        }
        let mut by_epoch = BTreeMap::<CommitEpoch, Vec<EdgeKey>>::new();
        let mut touched = BTreeSet::new();
        for item in indexes.versions(instant, scope) {
            let (epoch, change) = item?;
            if epoch <= checkpoint || epoch > head {
                continue;
            }
            if let Some((key, rev)) = EdgeKey::split(&change) {
                overlay.versions.insert((key, epoch), rev);
                by_epoch.entry(epoch).or_default().push(key);
                touched.insert(key);
            }
        }
        if checkpoint.0 != 0 {
            for key in touched {
                if let Some((_, row)) =
                    indexes.at_start(instant, scope, &key.spo(), key.start, checkpoint)?
                    && let Some((_, rev)) = EdgeKey::split(&row)
                {
                    overlay.versions.insert((key, checkpoint), rev);
                }
            }
        }
        for (epoch, keys) in by_epoch {
            overlay.commits.insert(epoch, keys);
        }
        Ok(overlay)
    }

    fn visible(
        &self,
        key: EdgeKey,
        epoch: CommitEpoch,
        at: Option<TimestampNs>,
    ) -> Option<Revision> {
        let entry = self
            .versions
            .range((key, self.checkpoint)..=(key, epoch))
            .next_back()?;
        let rev = entry.value();
        if rev.kind == ChangeKind::Retract
            || at.is_some_and(|t| {
                t < rev.valid.start() || rev.valid.end().is_some_and(|end| t >= end)
            })
        {
            return None;
        }
        Some(rev.clone())
    }

    pub(crate) fn view(
        &self,
        snapshot: SnapshotView,
        segments: &[SegmentId],
        files: &crate::segment_files::SegmentFiles,
    ) -> Result<Arc<DeltaAdjacencyView>> {
        let mut touched = BTreeSet::new();
        for entry in self
            .commits
            .range((Excluded(self.checkpoint), Included(snapshot.commit)))
        {
            touched.extend(entry.value().iter().copied());
        }
        let mut changes = Vec::new();
        let mut unknown: BTreeMap<NodeId, BTreeSet<EdgeKey>> = BTreeMap::new();
        for key in touched {
            // A shortened interval can remove a sealed edge at this business time.
            let base = self.visible(key, self.checkpoint, snapshot.valid_at);
            let current = self.visible(key, snapshot.commit, snapshot.valid_at);
            if current.is_none()
                && base.is_none()
                && !segments.is_empty()
                && !self.versions.contains_key(&(key, self.checkpoint))
            {
                unknown.entry(key.subject).or_default().insert(key);
            }
            if base == current {
                continue;
            }
            if let Some(base) = base {
                changes.push(key.delta(&base, ChangeKind::Retract));
            }
            if let Some(current) = current {
                changes.push(key.delta(&current, ChangeKind::Insert));
            }
        }
        // Imported OSEG edges can have no hot SPO baseline. Look up only the
        // affected source adjacencies when the new version is invisible.
        if !unknown.is_empty() {
            for &id in segments {
                let seg = files.open(id)?;
                if !seg.contents.starts_with(b"OSEG") {
                    continue;
                }
                let err = |e| crate::backend("read sealed baseline", e);
                let r = ontobase_segment::SegmentReader::open(&seg).map_err(err)?;
                if r.header().tenant != snapshot.branch.tenant {
                    return Err(Error::PermissionDenied);
                }
                for (&source, keys) in &unknown {
                    let Some(ord) = r.ordinal(source).map_err(err)? else {
                        continue;
                    };
                    for row in r
                        .neighbors(ord, ontobase_segment::Direction::Out)
                        .map_err(err)?
                    {
                        let fact = row.map_err(err)?;
                        if snapshot.valid_at.is_some_and(|at| {
                            at < fact.valid.start() || fact.valid.end().is_some_and(|end| at >= end)
                        }) {
                            continue;
                        }
                        if let Some((key, rev)) = EdgeKey::split(&FactChange {
                            kind: ChangeKind::Insert,
                            fact,
                        }) && keys.contains(&key)
                        {
                            changes.push(key.delta(&rev, ChangeKind::Retract));
                        }
                    }
                }
            }
        }
        Ok(Arc::new(DeltaAdjacencyView {
            snapshot,
            changes: changes.into(),
        }))
    }
}
