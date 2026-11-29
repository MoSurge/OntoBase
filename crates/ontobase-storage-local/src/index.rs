use std::{
    ops::Bound,
    pin::Pin,
    sync::atomic::{AtomicU64, Ordering},
    task::{Context, Poll},
};

use fjall::{Database, Keyspace, KeyspaceCreateOptions, OwnedWriteBatch, Readable, Snapshot};
use futures_core::Stream;
use ontobase_traits::{
    ChangeKind, CommitEpoch, CommittedFact, EncodedValue, Error, FactChange, FactKind, FactStream,
    NodeId, OspRange, PosRange, PredId, Result, SnapshotView, SpoKey, SpoRange, TenantId,
    TimestampNs,
};

use crate::{backend, corrupt, record};

type Scope = [u8; 10];

#[derive(Clone, Copy)]
enum Order {
    Spo,
    Pos,
    Osp,
}

fn descending_start(start: TimestampNs) -> [u8; 8] {
    (!((start.0 as u64) ^ (1u64 << 63))).to_be_bytes()
}

/// Every object tag has one fixed width, so a complete tuple is prefix-free.
fn tuple(scope: &Scope, order: Order, key: &SpoKey) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + 1 + 8 + 4 + key.object.as_bytes().len() + 16);
    out.extend_from_slice(scope);
    out.push(key.kind as u8);
    let s = key.subject.to_be_bytes();
    let p = key.predicate.to_be_bytes();
    let o = key.object.as_bytes();
    let fields: [&[u8]; 3] = match order {
        Order::Spo => [&s, &p, o],
        Order::Pos => [&p, o, &s],
        Order::Osp => [o, &s, &p],
    };
    for field in fields {
        out.extend_from_slice(field);
    }
    out
}

fn version_key(
    scope: &Scope,
    order: Order,
    key: &SpoKey,
    start: TimestampNs,
    epoch: CommitEpoch,
) -> Vec<u8> {
    let mut out = tuple(scope, order, key);
    out.extend_from_slice(&descending_start(start));
    out.extend_from_slice(&(!epoch.0).to_be_bytes());
    out
}

fn parse_key(
    raw: &[u8],
    scope: &Scope,
    order: Order,
) -> Result<(SpoKey, TimestampNs, CommitEpoch)> {
    if !raw.starts_with(scope) || raw.len() < 10 + 1 + 12 + 2 + 16 {
        return Err(corrupt("invalid index key or branch prefix"));
    }
    let kind = match raw[10] {
        0 => FactKind::Stated,
        1 => FactKind::Inferred,
        _ => return Err(corrupt("invalid index fact kind")),
    };
    let suffix = raw.len() - 16;
    let fields = &raw[11..suffix];
    let n = fields.len();
    let (subject, predicate, object) = match order {
        Order::Spo => (&fields[..8], &fields[8..12], &fields[12..]),
        Order::Pos => (&fields[n - 8..], &fields[..4], &fields[4..n - 8]),
        Order::Osp => (&fields[n - 12..n - 4], &fields[n - 4..], &fields[..n - 12]),
    };
    let start = !u64::from_be_bytes(record::fixed(&raw[suffix..suffix + 8])?) ^ (1u64 << 63);
    let epoch = !u64::from_be_bytes(record::fixed(&raw[suffix + 8..])?);
    Ok((
        SpoKey {
            subject: NodeId::from_be_bytes(record::fixed(subject)?)
                .map_err(|e| backend("decode subject", e))?,
            predicate: PredId::from_be_bytes(record::fixed(predicate)?),
            object: EncodedValue::from_bytes(object).map_err(|e| backend("decode object", e))?,
            kind,
        },
        TimestampNs(start as i64),
        CommitEpoch(epoch),
    ))
}

fn primary_version(scope: &Scope, row: fjall::KvPair) -> Result<(CommitEpoch, FactChange)> {
    let (raw, value) = row;
    let (key, start, epoch) = parse_key(&raw, scope, Order::Spo)?;
    let posting = record::primary_posting(&value)?;
    let (kind, valid) = record::interval(&posting, start)?;
    let tenant = TenantId(u16::from_be_bytes([scope[0], scope[1]]));
    let fact = record::decode_fact(&value, &posting, tenant, key, valid)?;
    Ok((epoch, FactChange { kind, fact }))
}

pub(crate) struct Indexes {
    pub(crate) full_spo_scans: AtomicU64,
    spo: Keyspace,
    pos: Keyspace,
    osp: Keyspace,
    db: Database,
}

impl Indexes {
    pub(crate) fn open(db: &Database) -> Result<Self> {
        let open = |name| {
            db.keyspace(name, KeyspaceCreateOptions::default)
                .map_err(|e| backend("open index", e))
        };
        Ok(Self {
            full_spo_scans: AtomicU64::default(),
            spo: open("CF_SPO")?,
            pos: open("CF_POS")?,
            osp: open("CF_OSP")?,
            db: db.clone(),
        })
    }

    pub(crate) fn write(
        &self,
        batch: &mut OwnedWriteBatch,
        scope: &Scope,
        epoch: CommitEpoch,
        change: &FactChange,
        index_pos: bool,
    ) -> Result<()> {
        let fact = &change.fact;
        if scope[..2] != fact.handle.tenant.0.to_be_bytes() {
            return Err(Error::PermissionDenied);
        }
        let key = SpoKey {
            kind: fact.handle.kind,
            subject: fact.subject,
            predicate: fact.predicate,
            object: fact.object,
        };
        let version = |order| version_key(scope, order, &key, fact.valid.start(), epoch);
        let posting = record::posting(change);
        batch.insert(
            &self.spo,
            version(Order::Spo),
            record::primary(fact, &posting)?,
        );
        batch.insert(&self.osp, version(Order::Osp), posting.as_slice());
        if index_pos {
            batch.insert(&self.pos, version(Order::Pos), posting.as_slice());
        }
        Ok(())
    }

    pub(crate) fn clone_branch(
        &self,
        snapshot: &Snapshot,
        batch: &mut OwnedWriteBatch,
        src: &Scope,
        dst: &Scope,
    ) -> Result<()> {
        if src[..2] != dst[..2] {
            return Err(Error::PermissionDenied);
        }
        for index in [&self.spo, &self.pos, &self.osp] {
            for row in snapshot.prefix(index, src) {
                let (key, value) = row
                    .into_inner()
                    .map_err(|e| backend("copy branch index", e))?;
                let mut key = key.to_vec();
                key[..dst.len()].copy_from_slice(dst);
                batch.insert(index, key, value);
            }
        }
        Ok(())
    }

    /// Recovery reads every durable mutation, including retractions and old epochs.
    pub(crate) fn versions(
        &self,
        snapshot: &Snapshot,
        scope: &Scope,
    ) -> impl Iterator<Item = Result<(CommitEpoch, FactChange)>> {
        self.full_spo_scans.fetch_add(1, Ordering::Relaxed);
        let rows = snapshot.prefix(&self.spo, scope);
        let scope = *scope;
        rows.map(move |row| {
            primary_version(
                &scope,
                row.into_inner()
                    .map_err(|e| backend("recover primary index", e))?,
            )
        })
    }

    /// Look up one sealed interval's baseline, preserving a winning tombstone.
    pub(crate) fn at_start(
        &self,
        snapshot: &Snapshot,
        scope: &Scope,
        key: &SpoKey,
        start: TimestampNs,
        at: CommitEpoch,
    ) -> Result<Option<(CommitEpoch, FactChange)>> {
        let first = version_key(scope, Order::Spo, key, start, at);
        let last = version_key(scope, Order::Spo, key, start, CommitEpoch(0));
        snapshot
            .range(&self.spo, first..=last)
            .next()
            .map(fjall::Guard::into_inner)
            .transpose()
            .map_err(|e| backend("load sealed edge baseline", e))?
            .map(|row| primary_version(scope, row))
            .transpose()
    }

    pub(crate) fn scan_spo(
        &self,
        snapshot: &Snapshot,
        scope: &Scope,
        range: SpoRange,
        view: &SnapshotView,
    ) -> Result<FactStream> {
        if matches!(range.start, Bound::Unbounded) && matches!(range.end, Bound::Unbounded) {
            self.full_spo_scans.fetch_add(1, Ordering::Relaxed);
        }
        let bounds = bounds(scope, range.start, range.end, |key| {
            tuple(scope, Order::Spo, &key)
        });
        self.scan(snapshot, scope, Order::Spo, bounds, view)
    }

    pub(crate) fn scan_pos(
        &self,
        snapshot: &Snapshot,
        scope: &Scope,
        range: PosRange,
        view: &SnapshotView,
    ) -> Result<FactStream> {
        let mut prefix = scope.to_vec();
        prefix.push(range.kind as u8);
        prefix.extend_from_slice(&range.predicate.to_be_bytes());
        let bounds = bounds(&prefix, range.start, range.end, |(object, subject)| {
            tuple(
                scope,
                Order::Pos,
                &SpoKey {
                    kind: range.kind,
                    subject,
                    predicate: range.predicate,
                    object,
                },
            )
        });
        self.scan(snapshot, scope, Order::Pos, bounds, view)
    }

    pub(crate) fn scan_osp(
        &self,
        snapshot: &Snapshot,
        scope: &Scope,
        range: OspRange,
        view: &SnapshotView,
    ) -> Result<FactStream> {
        let mut prefix = scope.to_vec();
        prefix.push(range.kind as u8);
        prefix.extend_from_slice(range.object.as_bytes());
        let bounds = bounds(&prefix, range.start, range.end, |(subject, predicate)| {
            tuple(
                scope,
                Order::Osp,
                &SpoKey {
                    kind: range.kind,
                    subject,
                    predicate,
                    object: range.object,
                },
            )
        });
        self.scan(snapshot, scope, Order::Osp, bounds, view)
    }

    fn scan(
        &self,
        snapshot: &Snapshot,
        scope: &Scope,
        order: Order,
        bounds: (Vec<u8>, Option<Vec<u8>>),
        view: &SnapshotView,
    ) -> Result<FactStream> {
        let partition = match order {
            Order::Spo => &self.spo,
            Order::Pos => &self.pos,
            Order::Osp => &self.osp,
        };
        let (start, end) = bounds;
        let upper = match end {
            Some(end) if end < start => Bound::Excluded(start.clone()),
            Some(end) => Bound::Excluded(end),
            None => Bound::Unbounded,
        };
        Ok(Box::pin(FactCursor {
            primary: self.spo.clone(),
            snapshot: snapshot.clone(),
            rows: snapshot.range(partition, (Bound::Included(start), upper)),
            scope: *scope,
            order,
            commit: view.commit,
            valid_at: view.valid_at,
            selected_group: Vec::new(),
            _db: self.db.clone(),
        }))
    }
}

/// Smallest cut strictly above every version of the supplied prefix.
fn successor(mut prefix: Vec<u8>) -> Option<Vec<u8>> {
    let index = prefix.iter().rposition(|&b| b < u8::MAX)?;
    prefix.truncate(index + 1);
    prefix[index] += 1;
    Some(prefix)
}

/// Normalize the public tuple bounds to one half-open physical range.
fn bounds<T>(
    scope: &[u8],
    start: Bound<T>,
    end: Bound<T>,
    encode: impl Fn(T) -> Vec<u8>,
) -> (Vec<u8>, Option<Vec<u8>>) {
    let start = match start {
        Bound::Unbounded => scope.to_vec(),
        Bound::Included(key) => encode(key),
        Bound::Excluded(key) => {
            // No physical key under this tuple exceeds its sixteen-byte temporal suffix.
            let mut key = encode(key);
            key.extend_from_slice(&[0xff; 16]);
            key.push(0);
            key
        }
    };
    let end = match end {
        Bound::Unbounded => successor(scope.to_vec()),
        Bound::Included(key) => successor(encode(key)),
        Bound::Excluded(key) => Some(encode(key)),
    };
    (start, end)
}

struct FactCursor {
    primary: Keyspace,
    snapshot: Snapshot,
    rows: fjall::Iter,
    scope: Scope,
    order: Order,
    commit: CommitEpoch,
    valid_at: Option<TimestampNs>,
    selected_group: Vec<u8>,
    // The database owns the directory lock and outlives this stream's iterator.
    _db: Database,
}

impl FactCursor {
    fn next_fact(&mut self) -> Result<Option<CommittedFact>> {
        for row in self.rows.by_ref() {
            let (raw, value) = row
                .into_inner()
                .map_err(|e| backend("scan fact index", e))?;
            let (key, start, epoch) = parse_key(&raw, &self.scope, self.order)?;
            let group = &raw[..raw.len() - 8];
            if epoch > self.commit || self.selected_group == group {
                continue;
            }
            // Resolve the transaction version first. An invisible or retracted
            // winner masks only older commits for this same valid start.
            self.selected_group.clear();
            self.selected_group.extend_from_slice(group);
            let posting = match self.order {
                Order::Spo => record::primary_posting(&value)?,
                _ => record::fixed(&value)?,
            };
            let (kind, valid) = record::interval(&posting, start)?;
            if kind == ChangeKind::Retract
                || self
                    .valid_at
                    .is_some_and(|t| t < start || valid.end().is_some_and(|end| t >= end))
            {
                continue;
            }
            let primary = match self.order {
                Order::Spo => value,
                _ => self
                    .snapshot
                    .get(
                        &self.primary,
                        version_key(&self.scope, Order::Spo, &key, start, epoch),
                    )
                    .map_err(|e| backend("resolve secondary posting", e))?
                    .ok_or_else(|| corrupt("secondary posting missing its primary fact"))?,
            };
            let tenant = TenantId(u16::from_be_bytes([self.scope[0], self.scope[1]]));
            let fact = record::decode_fact(&primary, &posting, tenant, key, valid)?;
            return Ok(Some(CommittedFact {
                fact,
                committed_at: epoch,
            }));
        }
        Ok(None)
    }
}

impl Stream for FactCursor {
    type Item = Result<CommittedFact>;
    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.next_fact().transpose())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn valid_start_descends_across_the_signed_domain() {
        let starts = [i64::MIN, -1, 0, 1, i64::MAX].map(|t| descending_start(TimestampNs(t)));
        assert!(starts.windows(2).all(|pair| pair[0] > pair[1]));
        assert_eq!(starts[0], [0xff; 8]);
        assert_eq!(starts[4], [0; 8]);
    }
}
