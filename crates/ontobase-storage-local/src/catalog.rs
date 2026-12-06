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
        let id = ontobase_segment::content_id(node_count, &contents);
        self.segments.install(
            &self.db,
            &UnifiedSegment {
                id,
                node_count,
                contents,
            },
            true,
        )?;
        Ok(id)
    }
    /// Rehash the full payload, including data pages skipped by normal opening.
    pub fn verify_segment(&self, id: SegmentId) -> Result<()> {
        let segment = self.segments.open(id)?;
        if segment.contents.starts_with(b"OSEG") {
            ontobase_segment::verify(&segment).map_err(|e| backend("verify segment", e))?;
        }
        Ok(())
    }

    fn validate_segment_set(
        &self,
        tenant: TenantId,
        ids: &[SegmentId],
    ) -> Result<Vec<crate::media::RegisteredSpec>> {
        let mut seen = HashSet::new();
        let mut graph = Vec::new();
        let mut specs = Vec::new();
        for &id in ids {
            if !seen.insert(id) {
                return Err(invalid("segments", "duplicate segment ID"));
            }
            let segment = self.segments.open(id)?;
            if segment.contents.starts_with(b"OSEG") {
                let header = ontobase_segment::inspect(&segment.contents)
                    .map_err(|e| backend("read segment header", e))?;
                if header.tenant != tenant {
                    return Err(Error::PermissionDenied);
                }
                if header.capabilities != 3 {
                    specs.extend(crate::media::vector_specs(&segment)?);
                }
                graph.push(segment);
            }
            if seen.len() > crate::compaction::MAX_SEGMENTS {
                return Err(invalid(
                    "segments",
                    "a published branch may contain at most eight segments",
                ));
            }
        }
        if graph.is_empty() {
            return Ok(specs);
        }
        if graph.len() != ids.len() {
            return Err(invalid(
                "segments",
                "a v1 graph must use v1 segments throughout",
            ));
        }
        ontobase_segment::verify_graph_set(&graph)
            .map_err(|e| backend("verify manifest graph", e))?;
        Ok(specs)
    }
}

#[async_trait]
impl CatalogControlPlane for LocalStorage {
    async fn open_lake_files(
        &self,
        source: &BranchVersion,
        domain: [u8; 32],
        layout: LakeLayout,
        limits: BundleLimits,
    ) -> Result<Arc<dyn LakeReader>> {
        self.pin_lake_files(source, domain, layout, limits)
    }
    async fn publish_lake(&self, projection: LakeProjection) -> Result<LakePublication> {
        self.publish_projection(projection)
    }
    async fn inspect_lake(
        &self,
        source: &BranchVersion,
        domain: [u8; 32],
    ) -> Result<LakePublication> {
        self.inspect_projection(source, domain)
    }
    async fn branch_version(&self, name: &BranchName) -> Result<BranchVersion> {
        self.active_branch(name)?.version()
    }
    async fn list_branches(
        &self,
        tenant: TenantId,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<BranchVersion>> {
        self.live_branches(tenant, after, limit)
    }
    async fn delete_branch(&self, expected: &BranchVersion) -> Result<()> {
        self.retire(expected)
    }
    async fn publish_schema(
        &self,
        expected: &BranchVersion,
        ontology: Bytes,
    ) -> Result<SemanticSnapshot> {
        self.publish_model(expected, &ontology)
    }
    async fn diff_rules(
        &self,
        left: &DiffSnapshot,
        right: &DiffSnapshot,
        budget: ReasoningBudget,
    ) -> Result<RuleDiff> {
        self.rule_difference(left, right, budget)
    }
    async fn warmup(&self, hint: &WarmupHint) -> Result<()> {
        self.warm_snapshot(hint)
    }
    async fn read_ontology_bounded(
        &self,
        source: &BranchVersion,
        limit: usize,
    ) -> Result<Option<Bytes>> {
        self.pinned_version(source)?;
        self.bounded_model(source, limit)
    }
    async fn read_ontology(&self, tenant: TenantId, epoch: SchemaEpoch) -> Result<Option<Bytes>> {
        self.ontology_bytes(tenant, epoch)
    }
    async fn read_manifest(
        &self,
        name: &BranchName,
        at: Option<CommitEpoch>,
    ) -> Result<SemanticSnapshot> {
        let Some(at) = at else {
            return Ok(self.active_branch(name)?.published.load().state.clone());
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
        let epoch = self.active_branch(name)?.published.load().state.schema;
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
        let state = delta.next;
        let branch = self.branch(&state.branch)?;
        let specs = {
            let pinned = branch.published.load();
            check_head(delta.expected_head, pinned.state.commit)?;
            if pinned.state.segments != state.segments {
                self.validate_segment_set(state.branch.tenant, &state.segments)?
            } else {
                Vec::new()
            }
        };
        // Files and their receipts are immutable. Recheck the branch head after
        // validating its proposed graph without holding the database writer.
        let mut clock = self.writer()?;
        branch.ensure_live()?;
        let head = branch.published.load();
        check_head(delta.expected_head, head.state.commit)?;
        let model = self.model(state.branch.tenant, state.schema)?;
        let empty = Default::default();
        let managed = model
            .as_ref()
            .map_or(&empty, |m| &m.definition().functional_at_time);
        if state.schema != head.state.schema {
            self.check_managed_migration(&branch, &head.state, managed)?;
        }
        if !managed.is_empty()
            && (state.segments != head.state.segments || state.lake != head.state.lake)
        {
            return Err(Error::Unsupported {
                operation: "external manifest replacement with managed timelines",
            });
        }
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
        self.stage_media_specs(&mut batch, &branch.scope, state.commit, &specs)?;
        if state.segments != head.state.segments
            || (state.lake.is_some() && state.lake != head.state.lake)
        {
            // An externally selected segment or lake view has no complete hot
            // SPO delta. Remember the earliest such epoch for historical L1.
            let key = [branch.scope.as_slice(), b"U"].concat();
            if !self
                .inference
                .contains_key(&key)
                .map_err(|e| backend("check source coverage", e))?
            {
                batch.insert(
                    &self.inference,
                    key,
                    state.commit.0.to_be_bytes().as_slice(),
                );
            }
        }
        if state.segments != head.state.segments {
            batch.remove(
                &self.compaction_index,
                crate::compaction::layout_key(&branch.scope),
            );
        }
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
        let source = self.active_branch(from)?;
        let id = clock
            .branch_id
            .checked_add(1)
            .ok_or_else(|| invalid("branch", "ID exhausted"))?;
        let dest = scope(name.tenant, id);
        let mut state = SemanticSnapshot {
            branch: name.clone(),
            ..source.published.load().state.clone()
        };
        // Archive grants and UUIDs belong to the source branch generation. A fork
        // re-exports its own authorized projection over the copied source facts.
        if let Some(ids) = &state.lake
            && self.archive_binding(&source.scope, ids)?
        {
            state.lake = None;
        }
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
        self.rdf_indexes
            .clone_branch(instant, &mut batch, &source.scope, &dest)?;
        for partition in [
            &self.properties,
            &self.action_ids,
            &self.extraction_origins,
            &self.memory_slots,
            &self.memory_dependents,
            self.dictionary.space(),
            &self.journal,
            &self.rdf_journal,
            &self.rdf_rows,
            &self.scoped_liveness,
            &self.media_journal,
            &self.compaction_index,
            &self.inference,
        ] {
            copy_scope(partition, instant, &mut batch, &source.scope, &dest)?;
        }
        for entry in instant.prefix(&self.history, source.scope) {
            let (key, value) = entry
                .into_inner()
                .map_err(|e| backend("copy historical branch manifest", e))?;
            let e = CommitEpoch(u64::from_be_bytes(crate::record::fixed(&key[10..])?));
            let mut view = manifest::decode(name, e, &value)?;
            if let Some(ids) = &view.lake
                && self.archive_binding(&source.scope, ids)?
            {
                view.lake = None;
            }
            batch.insert(
                &self.history,
                manifest::history_key(&dest, e),
                manifest::encode(&view)?,
            );
        }
        copy_scope(
            &self.memory_checkpoints,
            instant,
            &mut batch,
            &[source.scope.as_slice(), MEMORY_DESCRIPTOR_PREFIX].concat(),
            &[dest.as_slice(), MEMORY_DESCRIPTOR_PREFIX].concat(),
        )?;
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
    from: &[u8],
    to: &[u8],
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
