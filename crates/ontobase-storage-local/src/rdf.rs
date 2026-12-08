//! Independent assertion members live beside the native MVCC slots. The journal
//! and all its indexes share the source transaction and its format gate.
use std::{
    collections::BTreeSet,
    pin::Pin,
    task::{Context, Poll},
};

use futures_core::Stream;
use ontobase_segment::witness::{Cursor, frame, read_fact, write_fact};
use ontobase_traits::*;

use crate::{Batch, LocalStorage, backend, check_value_size, corrupt, invalid};

pub(super) struct Effects {
    pub fresh_nodes: BTreeSet<NodeId>,
    pub edits: Vec<RdfMemberChange>,
}

const MAX_MEMBERS: usize = 65_536;
const MAX_BYTES: usize = 8 << 20;

pub(super) fn encode_member(tenant: TenantId, member: &RdfMemberChange) -> Result<Vec<u8>> {
    let f = &member.change.fact;
    if f.handle.kind != FactKind::Stated
        || f.handle.trust != TrustTier::ExternalUntrusted
        || f.handle.tenant != tenant
        || f.handle.id.route_prefix() != tenant.0
    {
        return Err(Error::PermissionDenied);
    }
    if member.terms.is_empty() || member.terms.len() > MAX_BYTES {
        return Err(invalid("RDF assertion terms", "empty or oversized member"));
    }
    let mut row = Vec::new();
    write_fact(&mut row, tenant, f, member.change.kind)?;
    frame(&mut row, &member.terms)?;
    Ok(row)
}
fn decode_member(tenant: TenantId, bytes: &[u8]) -> Result<RdfMemberChange> {
    let mut input = Cursor(bytes);
    let change = read_fact(&mut input, tenant)?;
    let terms = input.frame()?;
    if !input.0.is_empty()
        || terms.is_empty()
        || terms.len() > MAX_BYTES
        || change.fact.handle.trust != TrustTier::ExternalUntrusted
        || change.fact.handle.kind != FactKind::Stated
        || change.fact.handle.id.route_prefix() != tenant.0
    {
        return Err(corrupt("invalid RDF member"));
    }
    Ok(RdfMemberChange {
        change,
        terms: Bytes::copy_from_slice(terms),
    })
}
pub(super) fn decode_journal(tenant: TenantId, bytes: &[u8]) -> Result<Vec<RdfMemberChange>> {
    let mut r = Cursor(bytes);
    if r.array::<1>()? != [1] || r.0.is_empty() || bytes.len() > MAX_BYTES {
        return Err(corrupt("invalid RDF source header"));
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    while !r.0.is_empty() {
        let member = decode_member(tenant, r.frame()?)?;
        if !seen.insert(member.change.fact.handle.id) || out.len() == MAX_MEMBERS {
            return Err(corrupt("duplicate RDF member or oversized batch"));
        }
        out.push(member);
    }
    Ok(out)
}

/// A physical ID is immutable even when a source is shortened or withdrawn.
pub(super) fn valid_transition(old: Option<&RdfMemberChange>, next: &RdfMemberChange) -> bool {
    let Some(old) = old else {
        return next.change.kind == ChangeKind::Insert;
    };
    let prior = &old.change.fact;
    let f = &next.change.fact;
    old.change.kind == ChangeKind::Insert
        && prior.subject == f.subject
        && prior.predicate == f.predicate
        && prior.object == f.object
        && prior.valid.start() == f.valid.start()
        && old.terms == next.terms
        && prior.handle == f.handle
        && prior.props_ref == f.props_ref
        && (next.change.kind != ChangeKind::Retract
            || (prior.valid == f.valid && prior.confidence == f.confidence))
}

impl LocalStorage {
    pub(super) fn has_rdf_members(&self, scope: &[u8; 10]) -> Result<bool> {
        Ok(self
            .rdf_journal
            .prefix(scope)
            .next()
            .map(fjall::Guard::key)
            .transpose()
            .map_err(|e| backend("read RDF coverage", e))?
            .is_some())
    }
    pub(super) fn stage_format(&self, batch: &mut Batch, required: u8) -> Result<()> {
        let current = self
            .settings
            .get("format-pos")
            .map_err(|e| backend("read storage format", e))?
            .ok_or_else(|| corrupt("missing format-pos"))?;
        match current.first() {
            Some(1..=3) if current[0] < required => {
                let mut next = current.to_vec();
                next[0] = required;
                batch.insert(&self.settings, "format-pos", next);
            }
            Some(1..=3) => {}
            _ => return Err(corrupt("invalid format-pos")),
        }
        Ok(())
    }
    pub(super) fn rdf_version(
        &self,
        scope: &[u8; 10],
        tenant: TenantId,
        at: CommitEpoch,
        id: FactId,
    ) -> Result<Option<RdfMemberChange>> {
        let prefix = [scope.as_slice(), &id.to_be_bytes()].concat();
        let lower = [prefix.as_slice(), &(!at.0).to_be_bytes()].concat();
        let upper = [prefix.as_slice(), &[0xff; 8]].concat();
        self.rdf_rows
            .range(lower..=upper)
            .next()
            .map(|guard| {
                let raw = guard.value().map_err(|e| backend("read RDF version", e))?;
                let value = decode_member(tenant, &raw)?;
                if value.change.fact.handle.id != id {
                    return Err(corrupt("RDF version identity"));
                }
                Ok(value)
            })
            .transpose()
    }
    pub(super) fn stage_rdf_member(
        &self,
        batch: &mut Batch,
        scope: &[u8; 10],
        tenant: TenantId,
        epoch: CommitEpoch,
        member: &RdfMemberChange,
    ) -> Result<Vec<u8>> {
        let row = encode_member(tenant, member)?;
        let f = &member.change.fact;
        batch.insert(
            &self.rdf_rows,
            [
                scope.as_slice(),
                &f.handle.id.to_be_bytes(),
                &(!epoch.0).to_be_bytes(),
            ]
            .concat(),
            row.as_slice(),
        );
        self.rdf_indexes.write(
            batch,
            scope,
            epoch,
            &member.change,
            self.pos.contains(&f.predicate),
        )?;
        Ok(row)
    }
    pub(super) fn stage_rdf(
        &self,
        batch: &mut Batch,
        scope: &[u8; 10],
        state: &SemanticSnapshot,
        epoch: CommitEpoch,
        effects: &Effects,
        control: &ActionControl,
    ) -> Result<()> {
        let tenant = state.branch.tenant;
        if effects.edits.is_empty() {
            return Ok(());
        }
        let mut seen = BTreeSet::new();
        let mut journal = vec![1];
        for member in &effects.edits {
            control.check()?;
            let f = &member.change.fact;
            let id = f.handle.id;
            if !seen.insert(id) || seen.len() > MAX_MEMBERS {
                return Err(invalid("RDF members", "duplicate ID or oversized batch"));
            }
            let old = self.rdf_version(scope, tenant, state.commit, id)?;
            if !valid_transition(old.as_ref(), member) {
                return Err(Error::PermissionDenied);
            }
            if old.is_none() {
                let prefix = [scope.as_slice(), &id.to_be_bytes()].concat();
                if self
                    .action_ids
                    .prefix(prefix)
                    .next()
                    .map(fjall::Guard::key)
                    .transpose()
                    .map_err(|e| backend("check native identity", e))?
                    .is_some()
                {
                    return Err(Error::PermissionDenied);
                }
            }
            let row = self.stage_rdf_member(batch, scope, tenant, epoch, member)?;
            if journal.len().saturating_add(row.len()).saturating_add(4) > MAX_BYTES {
                return Err(invalid("RDF member journal", "byte budget exceeded"));
            }
            frame(&mut journal, &row)?;
        }
        check_value_size("RDF member journal", journal.len())?;
        batch.insert(
            &self.rdf_journal,
            crate::manifest::history_key(scope, epoch),
            journal,
        );
        self.stage_format(batch, 3)
    }
    /// New resources may not collide with a historical fact endpoint, media
    /// owner or a catalog class. Do not disclose which check rejected a name.
    pub(super) fn check_fresh_resources(
        &self,
        scope: &[u8; 10],
        state: &SemanticSnapshot,
        effects: &Effects,
        control: &ActionControl,
    ) -> Result<()> {
        let fresh = &effects.fresh_nodes;
        if fresh.is_empty() {
            return Ok(());
        }
        if fresh.len() > MAX_MEMBERS
            || fresh.iter().any(
                |n| !matches!(n,NodeId::Entity(id) if id.route_prefix()==state.branch.tenant.0),
            )
        {
            return Err(Error::PermissionDenied);
        }
        // A registered host resource is required when external segments prevent
        // exhaustive source coverage. Reject before proposing an allocation.
        self.check_complete_stated(
            &SnapshotView {
                branch: state.branch.clone(),
                commit: state.commit,
                valid_at: None,
            },
            false,
        )?;
        let check = |f: &FactRecord| -> Result<()> {
            control.check()?;
            if fresh.contains(&f.subject)
                || matches!(f.object.decode(None),Ok(ontobase_id::Value::Node(n)) if fresh.contains(&n))
            {
                return Err(Error::PermissionDenied);
            }
            Ok(())
        };
        let mentioned = effects
            .edits
            .iter()
            .flat_map(|m| {
                let f = &m.change.fact;
                let target = match f.object.decode(None) {
                    Ok(ontobase_id::Value::Node(n)) => Some(n),
                    _ => None,
                };
                std::iter::once(f.subject).chain(target)
            })
            .collect::<BTreeSet<_>>();
        if !fresh.is_subset(&mentioned) {
            return Err(Error::PermissionDenied);
        }
        for index in [&self.indexes, &self.rdf_indexes] {
            for row in index.versions(&self.db.snapshot(), scope) {
                check(&row?.1.fact)?;
            }
        }
        self.visit_media_identities(state, control, check)?;
        let view = SnapshotView {
            branch: state.branch.clone(),
            commit: state.commit,
            valid_at: None,
        };
        if !self
            .read_scoped_liveness(
                &view,
                CommitEpoch(0),
                &fresh.iter().copied().collect::<Vec<_>>(),
            )?
            .is_empty()
        {
            return Err(Error::PermissionDenied);
        }
        Ok(())
    }
}

/// Two ordered, lazy snapshot cursors. Keep at most one row from either family.
pub(super) struct MergeRows {
    streams: [FactStream; 2],
    heads: [Option<CommittedFact>; 2],
    done: [bool; 2],
    order: PhysicalOrder,
}
#[derive(Clone, Copy)]
pub(super) enum PhysicalOrder {
    Spo,
    Pos,
    Osp,
}
impl MergeRows {
    pub(super) fn stream(
        native: FactStream,
        members: FactStream,
        order: PhysicalOrder,
    ) -> FactStream {
        Box::pin(Self {
            streams: [native, members],
            heads: [None, None],
            done: [false; 2],
            order,
        })
    }
}
impl Stream for MergeRows {
    type Item = Result<CommittedFact>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        for i in 0..2 {
            if !self.done[i] && self.heads[i].is_none() {
                match std::task::ready!(self.streams[i].as_mut().poll_next(cx)) {
                    Some(Ok(row)) => self.heads[i] = Some(row),
                    Some(Err(e)) => return Poll::Ready(Some(Err(e))),
                    None => self.done[i] = true,
                }
            }
        }
        use std::cmp::Ordering;
        let take = match (&self.heads[0], &self.heads[1]) {
            (None, None) => return Poll::Ready(None),
            (None, Some(_)) => 1,
            (Some(_), None) => 0,
            (Some(a), Some(b)) => {
                let (a, b) = (&a.fact, &b.fact);
                let tuple = match self.order {
                    PhysicalOrder::Spo => {
                        (a.subject, a.predicate, a.object).cmp(&(b.subject, b.predicate, b.object))
                    }
                    PhysicalOrder::Pos => {
                        (a.predicate, a.object, a.subject).cmp(&(b.predicate, b.object, b.subject))
                    }
                    PhysicalOrder::Osp => {
                        (a.object, a.subject, a.predicate).cmp(&(b.object, b.subject, b.predicate))
                    }
                };
                usize::from(
                    (a.handle.kind as u8)
                        .cmp(&(b.handle.kind as u8))
                        .then(tuple)
                        .then_with(|| b.valid.start().cmp(&a.valid.start()))
                        .then_with(|| a.handle.id.cmp(&b.handle.id))
                        == Ordering::Greater,
                )
            }
        };
        Poll::Ready(self.heads[take].take().map(Ok))
    }
}

/// Derived, append-only liveness index. A v0.2 binary may add media between opens,
/// so the coverage cursor advances with the indexed media in the same transaction.
pub(super) fn stage_liveness(
    space: &fjall::Keyspace,
    scope: &[u8; 10],
    epoch: CommitEpoch,
    bytes: &[u8],
    batch: &mut Batch,
) -> Result<()> {
    crate::journal::decode_nodes(&mut Cursor(bytes), |node, state| {
        batch.insert(
            space,
            [
                scope.as_slice(),
                &node.to_be_bytes(),
                &(!epoch.0).to_be_bytes(),
            ]
            .concat(),
            [u8::from(state)].as_slice(),
        );
    })?;
    batch.insert(space, scope.as_slice(), epoch.0.to_be_bytes().as_slice());
    Ok(())
}
pub(super) fn backfill_liveness(
    db: &fjall::Database,
    space: &fjall::Keyspace,
    media: &fjall::Keyspace,
    scope: &[u8; 10],
    head: CommitEpoch,
) -> Result<()> {
    let cursor = space
        .get(scope)
        .map_err(|e| backend("read node index cursor", e))?
        .map(|v| crate::record::fixed(&v).map(u64::from_be_bytes))
        .transpose()?
        .unwrap_or_default();
    if cursor > head.0 {
        return Err(corrupt("node index cursor ahead of source"));
    }
    let bounds = (
        std::ops::Bound::Excluded(crate::manifest::history_key(scope, CommitEpoch(cursor))),
        std::ops::Bound::Included(crate::manifest::history_key(scope, head)),
    );
    for row in media.range(bounds) {
        let (k, raw) = row
            .into_inner()
            .map_err(|e| backend("index historical liveness", e))?;
        let epoch = CommitEpoch(u64::from_be_bytes(crate::record::fixed(&k[10..])?));
        let mut batch = db.batch().durability(Some(fjall::PersistMode::SyncAll));
        stage_liveness(space, scope, epoch, &raw, &mut batch)?;
        crate::persist(batch)?;
    }
    Ok(())
}
impl LocalStorage {
    pub(super) fn read_scoped_liveness(
        &self,
        view: &SnapshotView,
        after: CommitEpoch,
        nodes: &[NodeId],
    ) -> Result<std::collections::BTreeMap<NodeId, bool>> {
        if after > view.commit || nodes.len() > 65536 {
            return Err(invalid("scoped liveness", "invalid range or lookup budget"));
        }
        let (branch, _) = self.pin(&view.branch, view.commit)?;
        let mut states = std::collections::BTreeMap::new();
        for node in nodes {
            let key = |epoch: u64| {
                [
                    branch.scope.as_slice(),
                    &node.to_be_bytes(),
                    &(!epoch).to_be_bytes(),
                ]
                .concat()
            };
            if let Some(row) = self
                .scoped_liveness
                .range(key(view.commit.0)..key(after.0))
                .next()
            {
                let raw = row
                    .value()
                    .map_err(|e| backend("lookup scoped node liveness", e))?;
                let alive = match raw.as_ref() {
                    [0] => false,
                    [1] => true,
                    _ => return Err(corrupt("invalid node liveness")),
                };
                states.insert(*node, alive);
            }
        }
        Ok(states)
    }
}
