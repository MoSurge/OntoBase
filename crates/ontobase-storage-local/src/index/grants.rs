//! Derived namespace/tag lookup. Each posting identifies a physical slot, not
//! a grant. Re-read its winning MVCC version to handle revocation, changes of
//! owner, native replacements and future-only assertions.
use super::*;
use ontobase_traits::{AuthContext, FactRecord, PolicyTagSet};
use std::sync::Arc;

type Partition = [u8; 32];

fn root(namespace: &str) -> Partition {
    blake3::derive_key(
        "OntoBase scoped postings namespace v2",
        namespace.as_bytes(),
    )
}
fn child(parent: Partition, tag: &str) -> Partition {
    let mut h = blake3::Hasher::new_keyed(&parent);
    h.update(tag.as_bytes());
    *h.finalize().as_bytes()
}
fn directory(scope: &Scope, partition: &Partition) -> Vec<u8> {
    [scope.as_slice(), partition.as_slice(), &[0]].concat()
}
fn postings(scope: &Scope, partition: &Partition) -> Vec<u8> {
    [scope.as_slice(), partition.as_slice(), &[1]].concat()
}
impl Indexes {
    pub(super) fn stage_grant(
        &self,
        batch: &mut OwnedWriteBatch,
        scope: &Scope,
        f: &FactRecord,
        version: &[u8],
    ) -> Result<()> {
        let (version, complement) = version
            .split_last_chunk::<8>()
            .ok_or_else(|| corrupt("truncated scoped commit"))?;
        let slot = version
            .strip_prefix(scope.as_slice())
            .ok_or_else(|| corrupt("invalid scoped index version"))?;
        let epoch = (!u64::from_be_bytes(*complement)).to_be_bytes();
        let mut part = root(&f.handle.namespace);
        for tag in f.handle.policy_tags.iter() {
            part = child(part, tag);
            let mut key = directory(scope, &part);
            key.extend(epoch);
            batch.insert(&self.grants, key, []);
        }
        let mut key = postings(scope, &part);
        key.extend_from_slice(slot);
        batch.insert(&self.grants, key, []);
        Ok(())
    }

    // The marker has no slot suffix. It cannot be visited by a domain scan.
    pub(crate) fn mark_scopes(
        &self,
        batch: &mut OwnedWriteBatch,
        scope: &Scope,
        epoch: CommitEpoch,
    ) {
        batch.insert(
            &self.grants,
            scope.as_slice(),
            epoch.0.to_be_bytes().as_slice(),
        );
    }
    pub(crate) fn backfill_scopes(&self, scope: &Scope, head: CommitEpoch) -> Result<()> {
        let marker = self
            .grants
            .get(scope)
            .map_err(|e| backend("read scope coverage", e))?;
        if marker.as_deref() == Some(head.0.to_be_bytes().as_slice()) {
            return Ok(());
        }
        let since = marker
            .map(|m| record::fixed(&m).map(u64::from_be_bytes))
            .transpose()?;
        if since.is_some_and(|e| e > head.0) {
            return Err(corrupt("scope coverage beyond manifest"));
        }
        let snapshot = self.db.snapshot();
        let mut batch = self
            .db
            .batch()
            .durability(Some(fjall::PersistMode::SyncAll));
        let mut count = 0;
        for guard in snapshot.prefix(&self.spo, scope) {
            let row = guard
                .into_inner()
                .map_err(|e| backend("backfill scoped grants", e))?;
            let key = row.0.clone();
            let (epoch, c) = primary_version(scope, row, self.members)?;
            if since.is_none_or(|e| epoch.0 > e)
                && c.kind == ChangeKind::Insert
                && c.fact.handle.kind == FactKind::Stated
            {
                self.stage_grant(&mut batch, scope, &c.fact, &key)?;
                count += 1;
                if count == 4096 {
                    crate::persist(batch)?;
                    batch = self
                        .db
                        .batch()
                        .durability(Some(fjall::PersistMode::SyncAll));
                    count = 0;
                }
            }
        }
        self.mark_scopes(&mut batch, scope, head);
        crate::persist(batch)
    }
    pub(crate) fn scoped_stated(
        &self,
        members: &Indexes,
        scope: Scope,
        ctx: &AuthContext,
    ) -> Result<FactStream> {
        let ordered = ctx.policy_tags.iter().cloned().collect::<Vec<_>>();
        Ok(Box::pin(Cursor {
            _db: self.db.clone(),
            snapshot: self.db.snapshot(),
            scope,
            ctx: ctx.clone(),
            tags: ordered,
            family: 0,
            path: Vec::new(),
            active: None,
            families: [
                (self.grants.clone(), self.spo.clone()),
                (members.grants.clone(), members.spo.clone()),
            ],
            partition: [0; 32],
        }))
    }
}
struct Cursor {
    _db: Database,
    snapshot: Snapshot,
    scope: Scope,
    ctx: AuthContext,
    tags: Vec<Arc<str>>,
    families: [(Keyspace, Keyspace); 2],
    family: usize,
    path: Vec<Prefix>,
    active: Option<fjall::Iter>,
    partition: Partition,
}
struct Prefix {
    partition: Partition,
    next_tag: usize,
}
enum Step {
    Continue,
    Row(CommittedFact),
    Done,
}
impl Cursor {
    /// Probe only names the caller supplied. A prefix introduced in a later
    /// commit cannot cause a historical request to walk a future subtree.
    fn advance_partition(&mut self) -> Result<()> {
        let (grants, _) = &self.families[self.family];
        let prefix = if let Some(parent) = self.path.last_mut() {
            let Some(tag) = self.tags.get(parent.next_tag) else {
                self.path.pop();
                if self.path.is_empty() {
                    self.family += 1;
                }
                return Ok(());
            };
            parent.next_tag += 1;
            let partition = child(parent.partition, tag);
            let start = directory(&self.scope, &partition);
            let mut end = start.clone();
            end.extend(self.ctx.snapshot.commit.0.to_be_bytes());
            if let Some(found) = self.snapshot.range(grants, start..=end).next() {
                found.key().map_err(|e| backend("read scoped prefix", e))?;
            } else {
                return Ok(());
            }
            Prefix {
                partition,
                next_tag: parent.next_tag,
            }
        } else {
            Prefix {
                partition: root(&self.ctx.namespace),
                next_tag: 0,
            }
        };
        self.partition = prefix.partition;
        self.active = Some(
            self.snapshot
                .prefix(grants, postings(&self.scope, &self.partition)),
        );
        self.path.push(prefix);
        Ok(())
    }
    fn step(&mut self) -> Result<Step> {
        if self.family >= self.families.len() {
            return Ok(Step::Done);
        }
        let Some(active) = self.active.as_mut() else {
            self.advance_partition()?;
            return Ok(Step::Continue);
        };
        let Some(guard) = active.next() else {
            self.active = None;
            return Ok(Step::Continue);
        };
        let (_, primary) = &self.families[self.family];
        let key = guard.key().map_err(|e| backend("read scoped posting", e))?;
        let suffix = key
            .get(self.scope.len() + 33..)
            .ok_or_else(|| corrupt("truncated scoped posting"))?;
        let slot = [self.scope.as_slice(), suffix].concat();
        let view = &self.ctx.snapshot;
        let from = [slot.as_slice(), &(!view.commit.0).to_be_bytes()].concat();
        let to = [slot.as_slice(), &[0xff; 8]].concat();
        let Some(version) = self.snapshot.range(primary, from..=to).next() else {
            return Ok(Step::Continue);
        };
        let row = version
            .into_inner()
            .map_err(|e| backend("resolve scoped version", e))?;
        let (committed_at, c) = primary_version(&self.scope, row, self.family == 1)?;
        let f = c.fact;
        let tags: &PolicyTagSet = &f.handle.policy_tags;
        if c.kind == ChangeKind::Insert
            && f.handle.kind == FactKind::Stated
            && f.handle.namespace == self.ctx.namespace
            && tags.is_subset(&self.ctx.policy_tags)
            && tags
                .iter()
                .fold(root(&f.handle.namespace), |part, tag| child(part, tag))
                == self.partition
            && view.valid_at.is_none_or(|at| f.valid.contains(at))
        {
            return Ok(Step::Row(CommittedFact {
                fact: f,
                committed_at,
            }));
        }
        Ok(Step::Continue)
    }
}
impl Stream for Cursor {
    type Item = Result<CommittedFact>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        for _ in 0..64 {
            match self.step() {
                Ok(Step::Continue) => {}
                Ok(Step::Row(row)) => return Poll::Ready(Some(Ok(row))),
                Ok(Step::Done) => return Poll::Ready(None),
                Err(err) => return Poll::Ready(Some(Err(err))),
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}
