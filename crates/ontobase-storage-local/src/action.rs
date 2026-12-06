//! Branch-scoped action receipts. The caller stages these in the same SyncAll
//! batch as the source journal, indexes and manifest.
use fjall::Keyspace;
use ontobase_traits::*;
use std::collections::BTreeMap;

use crate::{backend, check_value_size, corrupt, invalid};

const HEADER: usize = 1 + 32 + 8 + 4;

fn spo(row: &FactRecord) -> (NodeId, PredId, EncodedValue) {
    (row.subject, row.predicate, row.object)
}

fn identity_key(scope: &[u8; 10], row: &FactRecord) -> Vec<u8> {
    [
        scope.as_slice(),
        &row.handle.id.to_be_bytes(),
        &row.subject.to_be_bytes(),
        &row.predicate.to_be_bytes(),
        row.object.as_bytes(),
    ]
    .concat()
}

/// Ordinary Stated writes retain their existing behavior, including legacy
/// data containing ambiguous IDs. Actions must prove exactly one identity.
pub(crate) fn stage_identity(
    space: &Keyspace,
    batch: &mut fjall::OwnedWriteBatch,
    scope: &[u8; 10],
    row: &FactRecord,
) {
    batch.insert(space, identity_key(scope, row), []);
}

impl crate::LocalStorage {
    pub(crate) fn check_action_ids(
        &self,
        state: &SemanticSnapshot,
        scope: &[u8; 10],
        writes: &WriteBatch,
        control: &ActionControl,
        independent_members: bool,
    ) -> Result<()> {
        let view = SnapshotView {
            branch: state.branch.clone(),
            commit: state.commit,
            valid_at: None,
        };
        self.check_complete_stated(&view, false)?;
        let mut requested = BTreeMap::new();
        for edit in &writes.changes {
            control.check()?;
            let row = &edit.fact;
            let id = row.handle.id;
            if requested
                .insert(id, spo(row))
                .is_some_and(|old| old != spo(row))
            {
                return Err(Error::PermissionDenied);
            }
            let key = identity_key(scope, row);
            let prefix = &key[..18];
            for old in self.action_ids.prefix(prefix) {
                if old
                    .key()
                    .map_err(|e| backend("read historical fact identity", e))?
                    .as_ref()
                    != key
                {
                    return Err(Error::PermissionDenied);
                }
            }
            let inferred = [scope.as_slice(), b"I", &id.to_be_bytes()].concat();
            if self
                .inference
                .prefix(inferred)
                .next()
                .map(fjall::Guard::key)
                .transpose()
                .map_err(|e| backend("check inferred fact identity", e))?
                .is_some()
            {
                return Err(Error::PermissionDenied);
            }
        }
        match self
            .action_ids
            .get(scope)
            .map_err(|e| backend("read identity coverage", e))?
            .as_deref()
        {
            Some([1]) => return Ok(()),
            Some(_) => return Err(corrupt("invalid action identity coverage")),
            None => {}
        }
        // Pre-index databases may contain retired or superseded IDs. Check all
        // versions once for the whole action under its deadline. Keep this check
        // read-only so a rejected action never advances upgrade or source state.
        let check = |row: &FactRecord| {
            control.check()?;
            if requested.get(&row.handle.id).is_some_and(|triple| {
                independent_members || *triple != spo(row) || row.handle.kind != FactKind::Stated
            }) {
                return Err(Error::PermissionDenied);
            }
            Ok(())
        };
        for version in self.indexes.versions(&self.db.snapshot(), scope) {
            check(&version?.1.fact)?;
        }
        self.visit_media_identities(state, control, check)
    }
}

pub(crate) fn receipt_key(scope: &[u8; 10], key: &ActionReceiptKey) -> Result<Vec<u8>> {
    let mut encoded = scope.to_vec();
    for part in [&key.principal, &key.namespace, &key.action, &key.key] {
        if part.is_empty() || part.len().saturating_add(encoded.len() + 2) > usize::from(u16::MAX) {
            return Err(invalid(
                "action receipt key",
                "empty field or key exceeds 65535 bytes",
            ));
        }
        encoded.extend((part.len() as u16).to_be_bytes());
        encoded.extend(part.as_bytes());
    }
    Ok(encoded)
}

pub(crate) fn lookup(
    space: &Keyspace,
    key: &[u8],
    request_hash: &[u8; 32],
) -> Result<Option<ActionReceipt>> {
    let Some(row) = space
        .get(key)
        .map_err(|e| backend("read action receipt", e))?
    else {
        return Ok(None);
    };
    let row = Bytes::from_owner(row);
    let (header, output) = row
        .split_first_chunk::<HEADER>()
        .ok_or_else(|| corrupt("truncated action receipt"))?;
    let commit = u64::from_be_bytes(
        header[33..41]
            .try_into()
            .map_err(|_| corrupt("receipt epoch"))?,
    );
    let length = u32::from_be_bytes(
        header[41..]
            .try_into()
            .map_err(|_| corrupt("receipt length"))?,
    );
    if header[0] != 1 || output.len() != length as usize {
        return Err(corrupt("invalid action receipt version or output length"));
    }
    if &header[1..33] != request_hash {
        return Err(Error::IdempotencyConflict);
    }
    Ok(Some(ActionReceipt {
        commit: CommitEpoch(commit),
        output: row.slice(HEADER..),
    }))
}

pub(crate) struct PendingReceipt {
    pub rdf: Option<crate::rdf::Effects>,
    pub memory: Option<crate::memory::MemoryEffects>,
    pub texts: BTreeMap<u64, String>,
    pub origins: BTreeMap<FactId, ExtractionSupport>,
    pub key: Vec<u8>,
    pub request_hash: [u8; 32],
    pub output: Bytes,
    pub control: ActionControl,
}

impl PendingReceipt {
    pub fn stage(
        &self,
        space: &Keyspace,
        batch: &mut fjall::OwnedWriteBatch,
        commit: CommitEpoch,
    ) -> Result<()> {
        let size = self.output.len().saturating_add(HEADER);
        check_value_size("action receipt", size)?;
        let mut row = Vec::with_capacity(size);
        row.push(1);
        row.extend(self.request_hash);
        row.extend(commit.0.to_be_bytes());
        row.extend((self.output.len() as u32).to_be_bytes());
        row.extend_from_slice(&self.output);
        batch.insert(space, self.key.as_slice(), row);
        Ok(())
    }
}
