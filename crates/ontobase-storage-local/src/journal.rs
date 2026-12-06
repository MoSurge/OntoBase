//! Commit-ordered WAL projections. The manifest and both projections share one
//! Fjall write batch. Metadata-only epochs have a journal entry as well.
use crate::{LocalStorage, backend, check_value_size, corrupt, invalid, manifest::history_key};
use ontobase_traits::*;
use std::{
    ops::Bound::{Excluded, Included},
    sync::Arc,
};

pub(crate) const EMPTY: &[u8] = &[1];
/// A local compaction rewrites a certified representation of the same source facts.
pub(crate) const COMPACTION: &[u8] = &[3];

use ontobase_segment::witness::{
    Cursor, frame, read_fact, read_witness, write_fact, write_witness,
};
pub(crate) fn encode_facts(tenant: TenantId, changes: &[FactChange]) -> Result<Vec<u8>> {
    let mut out = EMPTY.to_vec();
    for change in changes {
        write_fact(&mut out, tenant, &change.fact, change.kind)?;
    }
    check_value_size("change journal", out.len())?;
    Ok(out)
}

pub(crate) fn encode_media(tenant: TenantId, media: &MediaBatch) -> Result<Vec<u8>> {
    let mut out = vec![1];
    let count =
        u32::try_from(media.nodes.len()).map_err(|_| invalid("nodes", "too many node writes"))?;
    out.extend(count.to_be_bytes());
    for &(node, alive) in &media.nodes {
        out.extend(node.to_be_bytes());
        out.push(u8::from(alive));
    }
    for field in &media.fields {
        write_witness(&mut out, tenant, field)?;
        out.push(u8::from(field.value.is_some()));
        match (&field.value, field.format) {
            (None, _) => {}
            (Some(FieldValue::Text(text)), FieldFormat::Text) => frame(&mut out, text.as_bytes())?,
            (Some(FieldValue::Dense(vector)), FieldFormat::Dense { dim, .. })
                if vector.len() == dim as usize && vector.iter().all(|x| x.is_finite()) =>
            {
                for component in vector.iter() {
                    out.extend(component.to_be_bytes());
                }
            }
            _ => {
                return Err(invalid(
                    "field value",
                    "payload does not match field format or has non-finite components",
                ));
            }
        }
    }
    check_value_size("media journal", out.len())?;
    Ok(out)
}
fn decode_legacy_media(bytes: &[u8], tenant: TenantId) -> Result<MediaBatch> {
    let mut input = Cursor(bytes);
    let mut result = MediaBatch::default();
    decode_nodes(&mut input, |node, state| result.nodes.push((node, state)))?;
    while !input.0.is_empty() {
        let mut field = read_witness(&mut input, tenant)?;
        if input.flag()? {
            field.value = Some(match field.format {
                FieldFormat::Dense { dim, .. } => {
                    let size = (dim as usize)
                        .checked_mul(4)
                        .ok_or_else(|| corrupt("dimension overflow"))?;
                    let values = input
                        .take(size)?
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .copied()
                        .map(f32::from_be_bytes)
                        .collect::<Vec<_>>();
                    if !values.iter().all(|v| v.is_finite()) {
                        return Err(corrupt("non-finite stored vector"));
                    }
                    FieldValue::Dense(values.into())
                }
                FieldFormat::Text => FieldValue::Text(Arc::from(
                    std::str::from_utf8(input.frame()?)
                        .map_err(|e| backend("decode journal UTF-8", e))?,
                )),
            });
        }
        result.fields.push(field);
    }
    Ok(result)
}

pub(super) fn decode_nodes(
    input: &mut Cursor<'_>,
    mut visit: impl FnMut(NodeId, bool),
) -> Result<()> {
    if !matches!(input.array::<1>()?, [1] | [2]) {
        return Err(corrupt("media journal version"));
    }
    for _ in 0..input.read_len()? {
        visit(input.node()?, input.flag()?);
    }
    Ok(())
}

impl LocalStorage {
    fn decode_journal_media(
        &self,
        scope: &[u8; 10],
        bytes: &[u8],
        tenant: TenantId,
    ) -> Result<media_v2::MediaBatch> {
        if bytes.first() == Some(&2) {
            self.decode_media_v2(scope, tenant, bytes)
        } else {
            decode_legacy_media(bytes, tenant).map(Into::into)
        }
    }
    pub(crate) fn read_deltas(
        &self,
        branch: &BranchName,
        after: CommitEpoch,
        through: CommitEpoch,
    ) -> Result<Vec<CommitDelta>> {
        self.deltas(branch, after, through, false)
    }
    pub(crate) fn read_available_deltas(
        &self,
        branch: &BranchName,
        after: CommitEpoch,
        through: CommitEpoch,
    ) -> Result<Vec<CommitDelta>> {
        self.deltas(branch, after, through, true)
    }
    fn deltas(
        &self,
        branch: &BranchName,
        after: CommitEpoch,
        through: CommitEpoch,
        allow_legacy: bool,
    ) -> Result<Vec<CommitDelta>> {
        let (pinned, _) = self.pin(branch, through)?;
        if after > through {
            return Err(invalid("checkpoint", "beyond snapshot"));
        }
        let bounds = (
            Excluded(history_key(&pinned.scope, after)),
            Included(history_key(&pinned.scope, through)),
        );
        let mut result = Vec::new();
        for entry in self.history.range(bounds) {
            let (key, manifest) = entry
                .into_inner()
                .map_err(|e| backend("read journal epochs", e))?;
            if key.len() != 18 {
                return Err(corrupt("invalid journal epoch key"));
            }
            let Some(data) = self
                .journal
                .get(&key)
                .map_err(|e| backend("read change journal", e))?
            else {
                if manifest.first() != Some(&1) {
                    return Err(corrupt("missing atomic change journal entry"));
                }
                if allow_legacy {
                    continue;
                }
                return Err(Error::Unsupported {
                    operation: "legacy change journal",
                });
            };
            let mut input = Cursor(&data);
            let has_media = match input.array()? {
                [1] => false,
                [3] | [4] if input.0.is_empty() => false,
                [2] => true,
                _ => return Err(corrupt("unknown change journal version")),
            };
            let mut changes = Vec::new();
            while !input.0.is_empty() {
                changes.push(read_fact(&mut input, branch.tenant)?);
            }
            let media = if has_media {
                let raw = self
                    .media_journal
                    .get(key)
                    .map_err(|e| backend("read media journal", e))?
                    .ok_or_else(|| corrupt("missing media journal entry"))?;
                self.decode_journal_media(&pinned.scope, &raw, branch.tenant)?
            } else {
                media_v2::MediaBatch::default()
            };
            result.push(CommitDelta {
                changes,
                nodes: media.nodes,
                fields: media.fields,
            });
        }
        Ok(result)
    }
    pub(crate) fn read_media_delta(
        &self,
        branch: &BranchName,
        after: CommitEpoch,
        through: CommitEpoch,
    ) -> Result<media_v2::MediaBatch> {
        let (pinned, _) = self.pin(branch, through)?;
        let mut nodes = std::collections::BTreeMap::new();
        let mut fields = std::collections::BTreeMap::new();
        self.visit_media(branch, after, through, |bytes| {
            let delta = self.decode_journal_media(&pinned.scope, bytes, branch.tenant)?;
            nodes.extend(delta.nodes);
            for field in delta.fields {
                fields.insert(field.scoped_key(), field);
            }
            Ok(())
        })?;
        Ok(media_v2::MediaBatch {
            nodes: nodes.into_iter().collect(),
            fields: fields.into_values().collect(),
        })
    }
    pub(crate) fn read_liveness(
        &self,
        branch: &BranchName,
        after: CommitEpoch,
        through: CommitEpoch,
    ) -> Result<std::collections::BTreeMap<NodeId, bool>> {
        let mut states = std::collections::BTreeMap::new();
        self.visit_media(branch, after, through, |bytes| {
            decode_nodes(&mut Cursor(bytes), |node, state| {
                states.insert(node, state);
            })
        })?;
        Ok(states)
    }
    /// Inspect pre-index field identities without allocating historical text
    /// or dense vectors. Node-liveness records have no fact identifiers.
    pub(crate) fn visit_media_identities(
        &self,
        state: &SemanticSnapshot,
        control: &ActionControl,
        mut visit: impl FnMut(&FactRecord) -> Result<()>,
    ) -> Result<()> {
        self.visit_media(&state.branch, CommitEpoch(0), state.commit, |bytes| {
            control.check()?;
            let mut input = Cursor(bytes);
            let version = input.array::<1>()?;
            if !matches!(version, [1] | [2]) {
                return Err(corrupt("media journal version"));
            }
            let node_bytes = input
                .read_len()?
                .checked_mul(9)
                .ok_or_else(|| corrupt("node count overflow"))?;
            input.take(node_bytes)?;
            if version == [2] {
                for _ in 0..input.read_len()? {
                    let mut row = Cursor(input.frame()?);
                    let fact = read_fact(&mut row, state.branch.tenant)?;
                    visit(&fact.fact)?;
                }
                return if input.0.is_empty() {
                    Ok(())
                } else {
                    Err(corrupt("trailing media journal"))
                };
            }
            while !input.0.is_empty() {
                let field = read_witness(&mut input, state.branch.tenant)?;
                visit(&field.fact)?;
                if input.flag()? {
                    match field.format {
                        FieldFormat::Text => {
                            input.frame()?;
                        }
                        FieldFormat::Dense { dim, .. } => {
                            let size = (dim as usize)
                                .checked_mul(4)
                                .ok_or_else(|| corrupt("dimension overflow"))?;
                            input.take(size)?;
                        }
                    }
                }
            }
            Ok(())
        })
    }

    fn visit_media(
        &self,
        branch: &BranchName,
        after: CommitEpoch,
        through: CommitEpoch,
        mut visit: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let (pinned, _) = self.pin(branch, through)?;
        if after > through {
            return Err(invalid("checkpoint", "beyond snapshot"));
        }
        let bounds = (
            Excluded(history_key(&pinned.scope, after)),
            Included(history_key(&pinned.scope, through)),
        );
        for entry in self.media_journal.range(bounds) {
            let (_, value) = entry
                .into_inner()
                .map_err(|e| backend("scan media journal", e))?;
            visit(&value)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CommitDelta {
    pub changes: Vec<FactChange>,
    pub nodes: Vec<(NodeId, bool)>,
    pub fields: Vec<media_v2::FieldChange>,
}
