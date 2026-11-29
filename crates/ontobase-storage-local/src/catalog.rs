use std::{collections::HashSet, sync::Arc};

use fjall::{Keyspace, OwnedWriteBatch as Batch, Readable, Snapshot};
use ontobase_traits::*;

use crate::{
    Branch, LocalStorage, Published, backend, check_head, corrupt, invalid, manifest, missing,
    overlay::Overlay, persist, scope,
};

impl LocalStorage {
    /// Store an immutable schema before publishing a manifest that selects it.
    pub fn register_schema(&self, tenant: TenantId, schema: &ImmutableTBox) -> Result<()> {
        if schema.epoch.0 == 0 {
            return Err(invalid("schema", "epoch zero is the empty schema"));
        }
        let _guard = self.writer()?;
        let key = manifest::schema_key(tenant, schema.epoch);
        let value = manifest::encode_schema(schema)?;
        crate::check_value_size("schema", value.len())?;
        if let Some(previous) = self
            .schemas
            .get(&key)
            .map_err(|e| backend("read schema", e))?
        {
            return if previous.as_ref() == value {
                Ok(())
            } else {
                Err(invalid(
                    "schema",
                    "epoch is already bound to a different schema",
                ))
            };
        }
        let mut batch = self.batch();
        batch.insert(&self.schemas, key, value);
        persist(batch)
    }

    /// Content addressing includes the ordinal bound as well as the segment bytes.
    pub fn put_segment(&self, node_count: u32, contents: Bytes) -> Result<SegmentId> {
        crate::check_value_size("segment", contents.len().saturating_add(4))?;
        let bytes = [node_count.to_be_bytes().as_slice(), contents.as_ref()].concat();
        let id = SegmentId(*blake3::hash(&bytes).as_bytes());
        let mut batch = self.batch();
        batch.insert(&self.segments, id.0.as_slice(), bytes);
        persist(batch)?;
        Ok(id)
    }
    pub(crate) fn segment(&self, id: SegmentId) -> Result<UnifiedSegment> {
        let raw = self
            .segments
            .get(id.0)
            .map_err(|e| backend("read segment", e))?
            .ok_or_else(|| missing("segment", blake3::Hash::from_bytes(id.0).to_string()))?;
        if blake3::hash(&raw).as_bytes() != &id.0 {
            return Err(corrupt("segment checksum"));
        }
        let count = raw.first_chunk().ok_or_else(|| corrupt("segment length"))?;
        let node_count = u32::from_be_bytes(*count);
        Ok(UnifiedSegment {
            id,
            node_count,
            contents: Bytes::from_owner(raw).slice(4..),
        })
    }
}

#[async_trait]
impl CatalogControlPlane for LocalStorage {
    async fn read_manifest(
        &self,
        name: &BranchName,
        at: Option<CommitEpoch>,
    ) -> Result<SemanticSnapshot> {
        let Some(at) = at else {
            return Ok(self.branch(name)?.published.load().state.clone());
        };
        let (branch, published) = self.pin(name, at)?;
        if at == published.state.commit {
            Ok(published.state.clone())
        } else {
            manifest::at(&self.history, &branch.scope, name, at)
        }
    }
    fn current_tbox(&self, tenant: TenantId, name: &BranchName) -> Result<Arc<ImmutableTBox>> {
        if name.tenant != tenant {
            return Err(Error::PermissionDenied);
        }
        let epoch = self.branch(name)?.published.load().state.schema;
        if epoch.0 == 0 {
            return Ok(Arc::new(ImmutableTBox {
                epoch,
                concepts: Arc::from([]),
                predicates: Arc::from([]),
            }));
        }
        let raw = self
            .schemas
            .get(manifest::schema_key(tenant, epoch))
            .map_err(|e| backend("read schema", e))?
            .ok_or_else(|| corrupt("missing referenced schema"))?;
        Ok(Arc::new(manifest::decode_schema(epoch, &raw)?))
    }

    async fn commit_manifest(&self, delta: ManifestDelta) -> Result<SemanticSnapshot> {
        let mut clock = self.writer()?;
        let state = delta.next;
        let branch = self.branch(&state.branch)?;
        let head = branch.published.load();
        check_head(delta.expected_head, head.state.commit)?;
        if state.commit <= head.state.commit {
            return Err(invalid("commit", "must advance the branch head"));
        }
        if state.commit.0 <= clock.epoch {
            return Err(Error::Conflict {
                expected: state.commit,
                actual: CommitEpoch(clock.epoch),
            });
        }
        if state.segment_checkpoint < head.state.segment_checkpoint
            || state.segment_checkpoint > head.state.commit
        {
            return Err(invalid(
                "segment_checkpoint",
                "must be between the prior checkpoint and branch head",
            ));
        }
        if state.schema.0 != 0
            && !self
                .schemas
                .contains_key(manifest::schema_key(state.branch.tenant, state.schema))
                .map_err(|e| backend("validate manifest schema", e))?
        {
            return Err(missing("schema", state.schema.0.to_string()));
        }
        let mut seen = HashSet::new();
        for id in state.segments.iter() {
            if !seen.insert(id) {
                return Err(invalid("segments", "duplicate segment ID"));
            }
            if !self
                .segments
                .contains_key(id.0)
                .map_err(|e| backend("validate manifest segment", e))?
            {
                return Err(missing(
                    "segment",
                    blake3::Hash::from_bytes(id.0).to_string(),
                ));
            }
        }
        let overlay = if state.segment_checkpoint == head.state.segment_checkpoint {
            head.overlay.clone()
        } else {
            Arc::new(Overlay::recover(
                &self.indexes,
                &self.db.snapshot(),
                &branch.scope,
                state.segment_checkpoint,
                head.state.commit,
            )?)
        };
        let mut batch = self.batch();
        self.stage_manifest(&mut batch, &branch.scope, &state)?;
        persist(batch)?;
        branch.published.store(Arc::new(Published {
            state: state.clone(),
            overlay,
        }));
        clock.epoch = state.commit.0;
        Ok(state)
    }

    async fn create_branch(&self, from: &BranchName, name: &BranchName) -> Result<BranchMeta> {
        if name.tenant != from.tenant {
            return Err(Error::PermissionDenied);
        }
        if name.name.is_empty() || name.name.len() > usize::from(u16::MAX) - 2 {
            return Err(invalid(
                "branch",
                "name must contain 1 to 65533 UTF-8 bytes",
            ));
        }
        let mut clock = self.writer()?;
        if self.branches.load().contains_key(name) {
            return Err(invalid("branch", "name already exists"));
        }
        let source = self.branch(from)?;
        let id = clock
            .branch_id
            .checked_add(1)
            .ok_or_else(|| invalid("branch", "ID exhausted"))?;
        let dest = scope(name.tenant, id);
        let state = SemanticSnapshot {
            branch: name.clone(),
            ..source.published.load().state.clone()
        };
        let head = state.commit;
        let instant = &self.db.snapshot();
        let overlay = Overlay::recover(
            &self.indexes,
            instant,
            &source.scope,
            state.segment_checkpoint,
            head,
        )?;
        let mut batch = self.batch();
        self.indexes
            .clone_branch(instant, &mut batch, &source.scope, &dest)?;
        for partition in [&self.history, &self.properties, self.dictionary.space()] {
            copy_scope(partition, instant, &mut batch, &source.scope, &dest)?;
        }
        self.publish_branch(batch, id, Branch::new(dest, state, overlay), &mut clock)?;
        Ok(BranchMeta {
            branch: name.clone(),
            head,
        })
    }
}

fn copy_scope(
    partition: &Keyspace,
    instant: &Snapshot,
    batch: &mut Batch,
    from: &[u8; 10],
    to: &[u8; 10],
) -> Result<()> {
    for row in instant.prefix(partition, from) {
        let (key, data) = row
            .into_inner()
            .map_err(|e| backend("copy branch baseline", e))?;
        let mut key = key.to_vec();
        key[..to.len()].copy_from_slice(to);
        batch.insert(partition, key, data);
    }
    Ok(())
}
