use std::sync::Arc;

use ontobase_id::Value;
use ontobase_traits::*;

use crate::{
    LocalStorage, Published, action, check_head, invalid, missing, overlay::Overlay, persist, props,
};

/// A shape result is relative to its pinned graph. Other failures are final
/// even if an unrelated writer has moved the branch meanwhile.
fn shape_result(result: Result<()>) -> Result<Option<Error>> {
    match result {
        Ok(()) => Ok(None),
        Err(error @ Error::ConstraintViolations { .. }) => Ok(Some(error)),
        Err(error) => Err(error),
    }
}

fn accept_candidate(
    validated: CommitEpoch,
    actual: CommitEpoch,
    expected: Option<CommitEpoch>,
    violation: Option<Error>,
    retries: &mut u32,
    max_retries: u32,
) -> Result<bool> {
    if let Some(expected) = expected {
        check_head(expected, actual)?;
    }
    if validated == actual {
        return violation.map_or(Ok(true), Err);
    }
    if *retries == max_retries {
        return Err(Error::Conflict {
            expected: validated,
            actual,
        });
    }
    *retries += 1;
    Ok(false)
}

#[async_trait]
impl ProtectedEvidenceV1 for LocalStorage {
    async fn lineage(
        &self,
        view: &SnapshotView,
        ids: &[FactId],
    ) -> Result<Vec<Vec<ExtractionSupport>>> {
        self.extraction_supports(view, ids).await
    }

    async fn descriptors(&self, view: &SnapshotView, ids: &[FactId]) -> Result<Vec<Option<Bytes>>> {
        self.memory_descriptors(view, ids).await
    }

    async fn witnesses(&self, view: &SnapshotView, ids: &[FactId]) -> Result<Vec<FactRecord>> {
        self.decision_facts(view, ids).await
    }
}

#[async_trait]
impl StorageBackend for LocalStorage {
    fn protected_evidence_v1(&self) -> Result<&dyn ProtectedEvidenceV1> {
        Ok(self)
    }

    async fn rdf_scope_candidates(&self, ctx: &AuthContext) -> Result<FactStream> {
        self.check_complete_stated(&ctx.snapshot, false)?;
        let (branch, _) = self.pin(&ctx.snapshot.branch, ctx.snapshot.commit)?;
        self.indexes
            .scoped_stated(&self.rdf_indexes, branch.scope, ctx)
    }
    async fn retain_stream_input(
        &self,
        source: &BranchVersion,
        partition: [u8; 32],
        seq: u64,
        record: Bytes,
    ) -> Result<()> {
        self.save_stream_input(source, partition, seq, &record)
    }
    async fn retained_stream_input(
        &self,
        source: &BranchVersion,
        partition: [u8; 32],
        seq: u64,
    ) -> Result<Option<Bytes>> {
        self.load_stream_input(source, partition, seq)
    }
    async fn export_bundle(
        &self,
        source: &BranchVersion,
        limits: BundleLimits,
    ) -> Result<BundleManifest> {
        self.capture_bundle(source, limits)
    }
    async fn read_bundle_chunk(
        &self,
        source: &BranchVersion,
        object: &BundleObject,
        offset: u64,
        length: u32,
    ) -> Result<Bytes> {
        self.read_export_chunk(source, object, offset, length)
    }
    async fn stage_bundle_chunk(
        &self,
        target: &BranchVersion,
        manifest: &BundleManifest,
        chunk: BundleChunk,
        limits: BundleLimits,
    ) -> Result<()> {
        self.receive_chunk(target, manifest, chunk, limits)
    }
    async fn import_bundle(
        &self,
        target: &BranchVersion,
        manifest: &BundleManifest,
        limits: BundleLimits,
    ) -> Result<SemanticSnapshot> {
        self.restore_bundle(target, manifest, limits, None, &manifest.root, None)
    }
    async fn lookup_bundle_import(
        &self,
        target: &BranchVersion,
        root: [u8; 32],
        key: &str,
    ) -> Result<Option<SemanticSnapshot>> {
        self.lookup_import_receipt(target, root, key)
    }
    async fn import_bundle_fenced(
        &self,
        target: &BranchVersion,
        manifest: &BundleManifest,
        limits: BundleLimits,
        lease: &WriteLease,
        idempotency_key: &str,
    ) -> Result<SemanticSnapshot> {
        self.restore_bundle(
            target,
            manifest,
            limits,
            Some(lease),
            idempotency_key.as_bytes(),
            None,
        )
    }
    async fn import_bundle_controlled(
        &self,
        target: &BranchVersion,
        manifest: &BundleManifest,
        limits: BundleLimits,
        lease: &WriteLease,
        idempotency_key: &str,
        control: &ActionControl,
    ) -> Result<SemanticSnapshot> {
        self.restore_bundle(
            target,
            manifest,
            limits,
            Some(lease),
            idempotency_key.as_bytes(),
            Some(control),
        )
    }
    async fn memory_descriptors(
        &self,
        view: &SnapshotView,
        ids: &[FactId],
    ) -> Result<Vec<Option<Bytes>>> {
        if ids.len() > 65_536 {
            return Err(invalid("memory descriptors", "read budget exceeded"));
        }
        let (branch, _) = self.pin(&view.branch, view.commit)?;
        let mut total = 0usize;
        ids.iter()
            .map(|id| {
                let key = crate::memory::descriptor_key(&branch.scope, *id);
                let Some(raw) = self
                    .memory_slots
                    .get(key)
                    .map_err(|e| crate::backend("read memory tier binding", e))?
                else {
                    return Ok(None);
                };
                let (epoch, _) = raw
                    .split_first_chunk::<8>()
                    .ok_or_else(|| crate::corrupt("tier creation epoch"))?;
                if u64::from_be_bytes(*epoch) > view.commit.0 {
                    return Ok(None);
                }
                total += raw.len() - 8;
                if total > 8 << 20 {
                    return Err(Error::ReasoningBudget {
                        epoch: view.commit,
                        stratum: None,
                        rule: None,
                        resource: "memory tier descriptor bytes",
                        used: total,
                        limit: 8 << 20,
                    });
                }
                Ok(Some(Bytes::from_owner(raw).slice(8..)))
            })
            .collect()
    }
    async fn memory_slot(
        &self,
        view: &SnapshotView,
        slot: MemorySlot,
    ) -> Result<Option<FactRecord>> {
        let (branch, _) = self.pin(&view.branch, view.commit)?;
        let snap = crate::manifest::at(&self.history, &branch.scope, &view.branch, view.commit)?;
        if !self
            .model(view.branch.tenant, snap.schema)?
            .is_some_and(|m| {
                m.definition()
                    .functional_at_time
                    .contains(&slot.predicate.get())
            })
        {
            return Err(Error::Unsupported {
                operation: "undeclared managed memory slot",
            });
        }
        self.fetch_slot(&branch, view, slot)
    }

    async fn lookup_memory_receipt(
        &self,
        key: &ActionReceiptKey,
        request_hash: [u8; 32],
    ) -> Result<Option<ActionReceipt>> {
        let branch = self.active_branch(&key.branch)?;
        let key = action::receipt_key(&branch.scope, key)?;
        action::lookup(&self.memory_receipts, &key, &request_hash)
    }

    async fn memory_dependents(
        &self,
        view: &SnapshotView,
        source: FactId,
        limit: usize,
    ) -> Result<Vec<FactId>> {
        let (branch, _) = self.pin(&view.branch, view.commit)?;
        let prefix = [branch.scope.as_slice(), &source.to_be_bytes()].concat();
        let mut ids = std::collections::BTreeSet::new();
        for (i, entry) in self.memory_dependents.prefix(&prefix).enumerate() {
            let key = entry
                .key()
                .map_err(|e| crate::backend("read memory reverse lineage", e))?;
            let tail: &[u8; 16] = key[prefix.len()..]
                .try_into()
                .map_err(|_| crate::corrupt("memory reverse lineage key"))?;
            if u64::from_be_bytes(crate::record::fixed(&tail[..8])?) > view.commit.0 {
                break;
            }
            if i >= limit {
                return Err(Error::ReasoningBudget {
                    epoch: view.commit,
                    stratum: None,
                    rule: None,
                    resource: "memory reverse lineage",
                    used: i + 1,
                    limit,
                });
            }
            ids.insert(
                FactId::from_be_bytes(crate::record::fixed(&tail[8..])?)
                    .map_err(|e| crate::corrupt(e.to_string()))?,
            );
        }
        Ok(ids.into_iter().collect())
    }

    async fn commit_memory(&self, req: MemoryCommit) -> Result<ActionReceipt> {
        let a = req.action;
        if req.lease.branch != a.key.branch {
            return Err(Error::Fenced);
        }
        let branch = self.active_branch(&a.key.branch)?;
        let pending = action::PendingReceipt {
            rdf: None,
            key: action::receipt_key(&branch.scope, &a.key)?,
            request_hash: a.request_hash,
            output: a.output,
            control: a.control,
            origins: Default::default(),
            texts: req.texts,
            memory: Some(crate::memory::MemoryEffects {
                advance_epoch: req.advance_epoch,
                schema: req.schema,
                slot: req.slot,
                origins: req.origins,
                checkpoint: req.checkpoint,
            }),
        };
        self.write_checked(
            a.writes,
            req.media.into(),
            WriteOptions {
                branch: a.key.branch,
                expected_head: Some(a.expected_head),
            },
            Some(pending),
            Some(&req.lease),
        )
        .await
    }

    async fn memory_checkpoint(
        &self,
        version: &BranchVersion,
        key: &[u8],
    ) -> Result<Option<MemoryCheckpoint>> {
        let _guard = self.writer()?;
        let branch = self.active_branch(&version.branch)?;
        branch.compare(version)?;
        self.read_checkpoint(&branch.scope, key)
    }

    async fn checkpoint_memory(
        &self,
        version: &BranchVersion,
        lease: &WriteLease,
        update: MemoryCheckpointUpdate,
    ) -> Result<()> {
        if update.key.starts_with(MEMORY_DESCRIPTOR_PREFIX) {
            return Err(Error::PermissionDenied);
        }
        let clock = self.writer()?;
        let branch = self.active_branch(&version.branch)?;
        self.check_fence(&branch, &clock, Some(lease))?;
        branch.compare(version)?;
        let mut batch = self.batch();
        self.stage_checkpoint(&mut batch, &branch.scope, &update)?;
        self.check_fence(&branch, &clock, Some(lease))?;
        persist(batch)
    }

    async fn acquire_write_lease(
        &self,
        expected: &BranchVersion,
        ttl: std::time::Duration,
    ) -> Result<WriteLease> {
        self.issue_lease(expected, ttl)
    }
    async fn apply_conditional(
        &self,
        writes: WriteBatch,
        media: MediaBatch,
        lease: &WriteLease,
        expected: CommitEpoch,
    ) -> Result<CommitEpoch> {
        let opts = WriteOptions {
            branch: lease.branch.clone(),
            expected_head: Some(expected),
        };
        Ok(self
            .write_checked(writes, media.into(), opts, None, Some(lease))
            .await?
            .commit)
    }
    async fn check_stated_snapshot_readonly(&self, view: &SnapshotView) -> Result<()> {
        self.check_complete_stated(view, false)
    }
    async fn check_stated_snapshot(&self, view: &SnapshotView) -> Result<()> {
        self.check_complete_stated(view, true)
    }
    async fn next_rdf_stated_commit(
        &self,
        branch: &BranchName,
        after: Option<CommitEpoch>,
        through: CommitEpoch,
    ) -> Result<Option<RdfStatedCommit>> {
        self.read_rdf_stated_commit(branch, after, through)
    }
    async fn rdf_graph_edges(
        &self,
        view: &SnapshotView,
        max_rows: usize,
    ) -> Result<Vec<EdgeDelta>> {
        let (branch, _) = self.pin(&view.branch, view.commit)?;
        if !self.has_rdf_members(&branch.scope)? {
            return Ok(Vec::new());
        }
        let instant = self.db.snapshot();
        let mut rows = self
            .rdf_indexes
            .bounded_members(&instant, &branch.scope, view, max_rows)?;
        let mut edges = Vec::new();
        while let Some(row) = std::future::poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
            let f = row?.fact;
            if let Value::Node(object) = f
                .object
                .decode(None)
                .map_err(|e| crate::corrupt(e.to_string()))?
            {
                edges.push(EdgeDelta {
                    kind: ChangeKind::Insert,
                    subject: f.subject,
                    predicate: f.predicate,
                    object,
                    handle: f.handle,
                    valid: f.valid,
                    confidence: f.confidence,
                    props_ref: f.props_ref,
                });
            }
        }
        Ok(edges)
    }
    async fn rdf_node_liveness(
        &self,
        view: &SnapshotView,
        after: CommitEpoch,
        nodes: &[NodeId],
    ) -> Result<std::collections::BTreeMap<NodeId, bool>> {
        self.read_scoped_liveness(view, after, nodes)
    }
    async fn rdf_members(
        &self,
        view: &SnapshotView,
        ids: &[FactId],
    ) -> Result<Vec<Option<RdfMemberChange>>> {
        if ids.len() > 65536 {
            return Err(invalid("RDF membership", "lookup budget exceeded"));
        }
        let (branch, _) = self.pin(&view.branch, view.commit)?;
        let mut bytes = 0usize;
        ids.iter()
            .map(|id| {
                let m = self
                    .rdf_version(&branch.scope, view.branch.tenant, view.commit, *id)?
                    .filter(|m| {
                        m.change.kind == ChangeKind::Insert
                            && view
                                .valid_at
                                .is_none_or(|t| m.change.fact.valid.contains(t))
                    });
                bytes = bytes.saturating_add(m.as_ref().map_or(0, |m| m.terms.len()));
                if bytes > 8 << 20 {
                    return Err(invalid("RDF membership", "lookup byte budget exceeded"));
                }
                Ok(m)
            })
            .collect()
    }
    async fn lookup_rdf_receipt(
        &self,
        key: &ActionReceiptKey,
        hash: [u8; 32],
    ) -> Result<Option<ActionReceipt>> {
        let key = action::receipt_key(&self.active_branch(&key.branch)?.scope, key)?;
        action::lookup(&self.rdf_receipts, &key, &hash)
    }
    async fn commit_rdf(&self, req: RdfCommit) -> Result<ActionReceipt> {
        let mut a = req.action;
        if req.lease.branch != a.key.branch {
            return Err(Error::Fenced);
        }
        if !a.writes.changes.is_empty()
            || req.members.len() > 65536
            || (req.members.is_empty()
                && (!a.writes.properties.is_empty()
                    || !req.texts.is_empty()
                    || !req.fresh_nodes.is_empty()))
        {
            return Err(invalid(
                "RDF members",
                "expected an independent member batch",
            ));
        }
        let branch = self.active_branch(&a.key.branch)?;
        a.writes.changes = req.members.iter().map(|m| m.change.clone()).collect();
        let pending = action::PendingReceipt {
            key: action::receipt_key(&branch.scope, &a.key)?,
            request_hash: a.request_hash,
            output: a.output,
            control: a.control,
            texts: req.texts,
            origins: Default::default(),
            memory: None,
            rdf: Some(crate::rdf::Effects {
                fresh_nodes: req.fresh_nodes,
                edits: req.members,
            }),
        };
        self.write_checked(
            a.writes,
            Default::default(),
            WriteOptions {
                branch: a.key.branch,
                expected_head: Some(a.expected_head),
            },
            Some(pending),
            Some(&req.lease),
        )
        .await
    }
    async fn next_stated_commit(
        &self,
        branch: &BranchName,
        after: Option<CommitEpoch>,
        through: CommitEpoch,
    ) -> Result<Option<StatedCommit>> {
        self.read_stated_commit(branch, after, through)
    }
    async fn entailed_checkpoint(
        &self,
        branch: &BranchName,
        at: Option<CommitEpoch>,
    ) -> Result<Option<EntailedCheckpoint>> {
        self.read_entailed_checkpoint(branch, at)
    }
    async fn publish_entailed(
        &self,
        branch: &BranchName,
        expected: Option<CommitEpoch>,
        checkpoint: EntailedCheckpoint,
        changes: Vec<FactChange>,
    ) -> Result<()> {
        self.commit_entailed(branch, expected, checkpoint, &changes)
    }
    async fn inferred_facts(&self, view: SnapshotView) -> Result<Vec<FactRecord>> {
        self.read_inferred(&view)
    }
    async fn compact(
        &self,
        branch: &BranchName,
        options: CompactionOptions,
    ) -> Result<CompactionReport> {
        LocalStorage::compact(self, branch, options).await
    }
    async fn apply_batch(&self, writes: WriteBatch, opts: WriteOptions) -> Result<CommitEpoch> {
        self.apply_multimodal(writes, MediaBatch::default(), opts)
            .await
    }

    async fn decision_facts(&self, view: &SnapshotView, ids: &[FactId]) -> Result<Vec<FactRecord>> {
        use fjall::Readable;
        use std::{future::poll_fn, ops::Bound};
        let (branch, _) = self.pin(&view.branch, view.commit)?;
        let snapshot = self.db.snapshot();
        let mut output = Vec::new();
        for id in ids {
            if let Some(member) =
                self.rdf_version(&branch.scope, view.branch.tenant, view.commit, *id)?
            {
                if member.change.kind == ChangeKind::Insert
                    && view
                        .valid_at
                        .is_none_or(|t| member.change.fact.valid.contains(t))
                {
                    output.push(member.change.fact);
                    if output.len() > 65536 {
                        return Err(invalid("decision witnesses", "read budget exceeded"));
                    }
                }
                continue;
            }
            let prefix = [branch.scope.as_slice(), &id.to_be_bytes()].concat();
            for row in snapshot.prefix(&self.action_ids, &prefix) {
                let raw = row
                    .key()
                    .map_err(|e| crate::backend("decision witness", e))?;
                let mut payload = raw
                    .get(prefix.len()..)
                    .ok_or_else(|| crate::corrupt("decision witness key"))?;
                let (subject, rest) = payload
                    .split_first_chunk::<8>()
                    .ok_or_else(|| crate::corrupt("decision subject"))?;
                payload = rest;
                let (role, obj) = payload
                    .split_first_chunk::<4>()
                    .ok_or_else(|| crate::corrupt("decision predicate"))?;
                let key = SpoKey {
                    kind: FactKind::Stated,
                    subject: NodeId::from_be_bytes(*subject)
                        .map_err(|e| crate::corrupt(e.to_string()))?,
                    predicate: PredId::from_be_bytes(*role),
                    object: EncodedValue::from_bytes(obj)
                        .map_err(|e| crate::corrupt(e.to_string()))?,
                };
                let mut stream = self.indexes.scan_spo(
                    &snapshot,
                    &branch.scope,
                    SpoRange {
                        start: Bound::Included(key.clone()),
                        end: Bound::Included(key),
                    },
                    view,
                )?;
                while let Some(f) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
                    let f = f?.fact;
                    if f.handle.id == *id {
                        output.push(f);
                    }
                    if output.len() > 65536 {
                        return Err(invalid("decision witnesses", "read budget exceeded"));
                    }
                }
            }
        }
        Ok(output)
    }
    async fn extraction_supports(
        &self,
        view: &SnapshotView,
        ids: &[FactId],
    ) -> Result<Vec<Vec<ExtractionSupport>>> {
        let (branch, _) = self.pin(&view.branch, view.commit)?;
        let snap = self.db.snapshot();
        use fjall::Readable;
        if snap
            .prefix(&self.extraction_origins, branch.scope)
            .next()
            .map(fjall::Guard::key)
            .transpose()
            .map_err(|e| crate::backend("read extraction coverage", e))?
            .is_none()
        {
            return Ok(vec![Vec::new(); ids.len()]);
        }
        let mut result = Vec::with_capacity(ids.len());
        for id in ids {
            let prefix = [branch.scope.as_slice(), &id.to_be_bytes()].concat();
            let mut roots = std::collections::BTreeSet::new();
            for row in snap.prefix(&self.extraction_origins, &prefix) {
                let (raw, guards) = row
                    .into_inner()
                    .map_err(|e| crate::backend("read extraction lineage", e))?;
                let tail = raw
                    .get(prefix.len()..)
                    .filter(|tail| matches!(tail.len(), 24 | 56))
                    .and_then(|s| s[..24].as_chunks::<8>().0.try_into().ok())
                    .ok_or_else(|| crate::corrupt("malformed extraction lineage"))?;
                let [epoch, passage, body]: &[[u8; 8]; 3] = tail;
                if u64::from_be_bytes(*epoch) > view.commit.0 {
                    break;
                }
                let (frames, tail) = guards.as_chunks::<8>();
                if !tail.is_empty() || frames.len() > 1024 {
                    return Err(crate::corrupt("invalid decision evidence"));
                }
                let evidence = frames
                    .iter()
                    .map(|f| FactId::from_be_bytes(*f).map_err(|e| crate::corrupt(e.to_string())))
                    .collect::<Result<_>>()?;
                roots.insert(ExtractionSupport {
                    evidence,
                    source: ExtractionSource {
                        passage: NodeId::from_be_bytes(*passage)
                            .map_err(|e| crate::corrupt(e.to_string()))?,
                        body: FactId::from_be_bytes(*body)
                            .map_err(|e| crate::corrupt(e.to_string()))?,
                    },
                });
                if roots.len() > 1024 {
                    return Err(invalid("extraction", "source proof budget exceeded"));
                }
            }
            result.push(roots.into_iter().collect());
        }
        Ok(result)
    }
    async fn commit_extraction(&self, req: ExtractionCommit) -> Result<ActionReceipt> {
        let action = req.action;
        let changed_ids: std::collections::BTreeSet<_> = action
            .writes
            .changes
            .iter()
            .map(|r| r.fact.handle.id)
            .collect();
        if action.writes.changes.is_empty()
            || !changed_ids.iter().eq(req.origins.keys())
            || action.writes.changes.iter().any(|c| {
                c.fact.handle.trust != TrustTier::ExternalUntrusted
                    || !req.origins.contains_key(&c.fact.handle.id)
            })
        {
            return Err(Error::PermissionDenied);
        }
        if req.lease.branch != action.key.branch {
            return Err(Error::Fenced);
        }
        let branch = self.branch(&action.key.branch)?;
        let pending = action::PendingReceipt {
            rdf: None,
            memory: None,
            key: action::receipt_key(&branch.scope, &action.key)?,
            request_hash: action.request_hash,
            output: action.output,
            control: action.control,
            texts: req.texts,
            origins: req.origins,
        };
        self.write_checked(
            action.writes,
            media_v2::MediaBatch::default(),
            WriteOptions {
                branch: action.key.branch,
                expected_head: Some(action.expected_head),
            },
            Some(pending),
            Some(&req.lease),
        )
        .await
    }

    async fn lookup_action_receipt(
        &self,
        key: &ActionReceiptKey,
        request_hash: [u8; 32],
    ) -> Result<Option<ActionReceipt>> {
        let key = action::receipt_key(&self.branch(&key.branch)?.scope, key)?;
        let _guard = self.writer()?;
        action::lookup(&self.action_receipts, &key, &request_hash)
    }

    async fn commit_action(&self, action: ActionCommit) -> Result<ActionReceipt> {
        let branch = self.branch(&action.key.branch)?;
        let pending = action::PendingReceipt {
            rdf: None,
            memory: None,
            origins: Default::default(),
            texts: Default::default(),
            key: action::receipt_key(&branch.scope, &action.key)?,
            request_hash: action.request_hash,
            output: action.output,
            control: action.control,
        };
        self.write_checked(
            action.writes,
            media_v2::MediaBatch::default(),
            WriteOptions {
                branch: action.key.branch,
                expected_head: Some(action.expected_head),
            },
            Some(pending),
            None,
        )
        .await
    }

    async fn apply_multimodal(
        &self,
        writes: WriteBatch,
        media: MediaBatch,
        opts: WriteOptions,
    ) -> Result<CommitEpoch> {
        self.apply_multimodal_v2(writes, media.into(), opts).await
    }

    async fn apply_multimodal_v2(
        &self,
        writes: WriteBatch,
        media: media_v2::MediaBatch,
        opts: WriteOptions,
    ) -> Result<CommitEpoch> {
        Ok(self
            .write_checked(writes, media, opts, None, None)
            .await?
            .commit)
    }

    async fn media_delta(
        &self,
        view: &SnapshotView,
        checkpoint: CommitEpoch,
    ) -> Result<MediaBatch> {
        let media = self.media_delta_v2(view, checkpoint).await?;
        let fields = media
            .fields
            .into_iter()
            .filter(|f| crate::FieldFormat::try_from(f.format).is_ok())
            .map(TryInto::try_into)
            .collect::<Result<_>>()?;
        Ok(MediaBatch {
            nodes: media.nodes,
            fields,
        })
    }
    async fn media_delta_v2(
        &self,
        view: &SnapshotView,
        checkpoint: CommitEpoch,
    ) -> Result<media_v2::MediaBatch> {
        self.read_media_delta(&view.branch, checkpoint, view.commit)
    }

    async fn media_slot_definition(
        &self,
        view: &SnapshotView,
        predicate: PredId,
        model_id: u32,
        modality: media_v2::Modality,
    ) -> Result<Option<Bytes>> {
        self.definition_at(view, (predicate, model_id, modality))
    }
    async fn node_liveness(
        &self,
        view: &SnapshotView,
        checkpoint: CommitEpoch,
    ) -> Result<std::collections::BTreeMap<NodeId, bool>> {
        self.read_liveness(&view.branch, checkpoint, view.commit)
    }

    async fn scan_spo(&self, range: SpoRange, snapshot: SnapshotView) -> Result<FactStream> {
        let (branch, _) = self.pin(&snapshot.branch, snapshot.commit)?;
        let instant = self.db.snapshot();
        let native = self
            .indexes
            .scan_spo(&instant, &branch.scope, range.clone(), &snapshot)?;
        if !self.has_rdf_members(&branch.scope)? {
            return Ok(native);
        }
        let rdf = self
            .rdf_indexes
            .scan_spo(&instant, &branch.scope, range, &snapshot)?;
        Ok(crate::rdf::MergeRows::stream(
            native,
            rdf,
            crate::rdf::PhysicalOrder::Spo,
        ))
    }
    async fn scan_pos(&self, range: PosRange, snapshot: SnapshotView) -> Result<FactStream> {
        let (branch, _) = self.pin(&snapshot.branch, snapshot.commit)?;
        if !self.pos.contains(&range.predicate) {
            return Err(Error::PosIndexDisabled {
                predicate: range.predicate,
            });
        }
        let instant = self.db.snapshot();
        let native = self
            .indexes
            .scan_pos(&instant, &branch.scope, range.clone(), &snapshot)?;
        if !self.has_rdf_members(&branch.scope)? {
            return Ok(native);
        }
        let rdf = self
            .rdf_indexes
            .scan_pos(&instant, &branch.scope, range, &snapshot)?;
        Ok(crate::rdf::MergeRows::stream(
            native,
            rdf,
            crate::rdf::PhysicalOrder::Pos,
        ))
    }
    async fn scan_osp(&self, range: OspRange, snapshot: SnapshotView) -> Result<FactStream> {
        let (branch, _) = self.pin(&snapshot.branch, snapshot.commit)?;
        let instant = self.db.snapshot();
        let native = self
            .indexes
            .scan_osp(&instant, &branch.scope, range.clone(), &snapshot)?;
        if !self.has_rdf_members(&branch.scope)? {
            return Ok(native);
        }
        let rdf = self
            .rdf_indexes
            .scan_osp(&instant, &branch.scope, range, &snapshot)?;
        Ok(crate::rdf::MergeRows::stream(
            native,
            rdf,
            crate::rdf::PhysicalOrder::Osp,
        ))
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
            .intern(&self.db, &self.active_branch(name)?.scope, text)
    }
    async fn intern_texts(&self, name: &BranchName, texts: &[&str]) -> Result<Vec<u64>> {
        let _guard = self.writer()?;
        self.dictionary
            .intern_many(&self.db, &self.active_branch(name)?.scope, texts)
    }
    async fn resolve_text_bounded(
        &self,
        view: &SnapshotView,
        id: u64,
        max_bytes: usize,
    ) -> Result<String> {
        let (branch, _) = self.pin(&view.branch, view.commit)?;
        self.dictionary
            .resolve_bounded(&branch.scope, id, view.commit, max_bytes)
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
        let state = if snapshot.commit == head.state.commit {
            head.state.clone()
        } else {
            crate::manifest::at(
                &self.history,
                &branch.scope,
                &snapshot.branch,
                snapshot.commit,
            )?
        };
        let checkpoint = state.segment_checkpoint;
        if checkpoint == head.overlay.checkpoint {
            return head.overlay.view(snapshot, &state.segments, &self.segments);
        }
        let historic = Overlay::recover(
            &self.indexes,
            &self.db.snapshot(),
            &branch.scope,
            checkpoint,
            snapshot.commit,
        )?;
        historic.view(snapshot, &state.segments, &self.segments)
    }
}

impl LocalStorage {
    pub(crate) async fn write_checked(
        &self,
        writes: WriteBatch,
        media: media_v2::MediaBatch,
        opts: WriteOptions,
        receipt: Option<action::PendingReceipt>,
        lease: Option<&WriteLease>,
    ) -> Result<ActionReceipt> {
        let branch = if let Some(lease) = lease {
            // Reject a wrong holder before reporting heads or evaluating SHACL on this branch.
            let clock = self.writer()?;
            let branch = self
                .branches
                .load()
                .get(&opts.branch)
                .cloned()
                .ok_or(Error::Fenced)?;
            self.check_fence(&branch, &clock, Some(lease))?;
            branch
        } else {
            self.active_branch(&opts.branch)?
        };
        let mut base = branch.published.load_full();
        if let Some(action) = &receipt {
            let clock = self.writer()?;
            self.check_fence(&branch, &clock, lease)?;
            if action
                .memory
                .as_ref()
                .is_some_and(|m| m.schema != branch.published.load().state.schema)
            {
                return Err(Error::Fenced);
            }
            if let Some(saved) = action::lookup(
                self.receipt_space(action),
                &action.key,
                &action.request_hash,
            )? {
                return Ok(saved);
            }
            action.control.check()?;
        }
        if writes
            .changes
            .iter()
            .any(|change| change.fact.handle.kind != FactKind::Stated)
            || media
                .fields
                .iter()
                .any(|field| field.fact.handle.kind != FactKind::Stated)
        {
            return Err(invalid("fact kind", "assertions require a stated fact"));
        }
        let guard_memory = |state: &SemanticSnapshot| {
            self.check_memory_writes(
                &branch,
                state,
                &writes,
                &media,
                receipt.as_ref().and_then(|r| r.memory.as_ref()),
            )
        };
        guard_memory(&base.state)?;
        let rdf = receipt.as_ref().and_then(|r| r.rdf.as_ref());
        let mut encoded = if rdf.is_some() {
            vec![4]
        } else {
            crate::journal::encode_facts(opts.branch.tenant, &writes.changes)?
        };
        let (media_bytes, specs) = self.prepare_media(&branch.scope, opts.branch.tenant, &media)?;
        if !media.nodes.is_empty() || !media.fields.is_empty() {
            encoded[0] = 2;
        }
        let mut retries = 0;
        let (mut clock, base) = loop {
            if let Some(expected) = opts.expected_head {
                check_head(expected, base.state.commit)?;
            }
            let violation = shape_result(
                self.validate_candidate(
                    &base.state,
                    &writes,
                    receipt.as_ref().map(|r| &r.texts),
                    rdf.is_some(),
                )
                .await,
            )?;
            let clock = self.writer()?;
            self.check_fence(&branch, &clock, lease)?;
            if receipt
                .as_ref()
                .and_then(|r| r.memory.as_ref())
                .is_some_and(|m| m.schema != branch.published.load().state.schema)
            {
                return Err(Error::Fenced);
            }
            if let Some(action) = &receipt
                && let Some(saved) = action::lookup(
                    self.receipt_space(action),
                    &action.key,
                    &action.request_hash,
                )?
            {
                return Ok(saved);
            }
            let actual = branch.published.load().state.commit;
            if accept_candidate(
                base.state.commit,
                actual,
                opts.expected_head,
                violation,
                &mut retries,
                self.options.max_shacl_retries,
            )? {
                break (clock, base);
            }
            base = branch.published.load_full();
            guard_memory(&base.state)?;
        };
        if let Some(action) = &receipt
            && writes.changes.is_empty()
            && writes.properties.is_empty()
            && media.fields.is_empty()
            && media.nodes.is_empty()
            && !action
                .memory
                .as_ref()
                .is_some_and(|m| m.advance_epoch || !m.origins.is_empty())
        {
            if !action.texts.is_empty() {
                return Err(invalid("memory dictionary", "no source changes"));
            }
            let mut batch = self.batch();
            if let Some(effects) = &action.memory {
                self.stage_memory(
                    &mut batch,
                    &branch,
                    &base.state,
                    base.state.commit,
                    &writes,
                    effects,
                )?;
            }
            action.stage(self.receipt_space(action), &mut batch, base.state.commit)?;
            action.control.check()?;
            self.check_fence(&branch, &clock, lease)?;
            persist(batch)?;
            return Ok(ActionReceipt {
                commit: base.state.commit,
                output: action.output.clone(),
            });
        }
        let commit = CommitEpoch(
            clock
                .epoch
                .checked_add(1)
                .ok_or_else(|| invalid("commit", "epoch exhausted"))?,
        );
        let mut batch = self.batch();
        if let Some(action) = &receipt {
            self.check_action_ids(
                &base.state,
                &branch.scope,
                &writes,
                &action.control,
                rdf.is_some(),
            )?;
            if let Some(effects) = rdf {
                self.check_fresh_resources(&branch.scope, &base.state, effects, &action.control)?;
                self.stage_rdf(
                    &mut batch,
                    &branch.scope,
                    &base.state,
                    commit,
                    effects,
                    &action.control,
                )?;
            }
            if let Some(effects) = &action.memory {
                self.stage_memory(&mut batch, &branch, &base.state, commit, &writes, effects)?;
            }
        }
        let check_rdf_id = rdf.is_none() && self.has_rdf_members(&branch.scope)?;
        for row in writes
            .changes
            .iter()
            .map(|edit| &edit.fact)
            .chain(media.fields.iter().map(|field| &field.fact))
        {
            if check_rdf_id
                && self
                    .rdf_version(
                        &branch.scope,
                        opts.branch.tenant,
                        base.state.commit,
                        row.handle.id,
                    )?
                    .is_some()
            {
                return Err(Error::PermissionDenied);
            }
            action::stage_identity(&self.action_ids, &mut batch, &branch.scope, row);
        }
        let mut promoted = None;
        if let Some(action) = &receipt {
            let texts = action
                .texts
                .values()
                .map(String::as_str)
                .collect::<Vec<_>>();
            let (ids, table) = self
                .dictionary
                .stage_many(&mut batch, &branch.scope, &texts)?;
            if !ids.iter().eq(action.texts.keys()) {
                return Err(Error::IdempotencyConflict);
            }
            promoted = table;
            for (id, source) in &action.origins {
                let key = [
                    branch.scope.as_slice(),
                    &id.to_be_bytes(),
                    &commit.0.to_be_bytes(),
                    &source.source.passage.to_be_bytes(),
                    &source.source.body.to_be_bytes(),
                ]
                .concat();
                if source.evidence.len() > 1024 {
                    return Err(invalid("decision witnesses", "too many roots"));
                }
                let guards = source
                    .evidence
                    .iter()
                    .flat_map(|f| f.to_be_bytes())
                    .collect::<Vec<_>>();
                batch.insert(&self.extraction_origins, key, guards);
            }
        }
        self.stage_media_specs(&mut batch, &branch.scope, commit, &specs)?;
        props::stage(&self.properties, &mut batch, &branch.scope, commit, &writes)?;
        for change in &writes.changes {
            let f = &change.fact;
            if let Value::DictRef(id) = f
                .object
                .decode(None)
                .map_err(|e| invalid("object", e.to_string()))?
                && !receipt.as_ref().is_some_and(|r| r.texts.contains_key(&id))
                && !self.dictionary.contains(&branch.scope, id)?
            {
                return Err(missing("dictionary row", id.to_string()));
            }
            if rdf.is_some() {
                continue;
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
            if rdf.is_some() { &[] } else { &writes.changes },
        )?;
        let state = SemanticSnapshot {
            commit,
            ..base.state.clone()
        };
        self.stage_manifest_delta(&mut batch, &branch.scope, &state, &encoded)?;
        if !media.nodes.is_empty() || !media.fields.is_empty() {
            batch.insert(
                &self.media_journal,
                crate::manifest::history_key(&branch.scope, commit),
                media_bytes.as_slice(),
            );
            crate::rdf::stage_liveness(
                &self.scoped_liveness,
                &branch.scope,
                commit,
                &media_bytes,
                &mut batch,
            )?;
        }
        if let Some(action) = &receipt {
            action.stage(self.receipt_space(action), &mut batch, commit)?;
            action.control.check()?;
        }
        #[cfg(test)]
        crate::recovery_tests::crash_at("before");
        self.check_fence(&branch, &clock, lease)?;
        persist(batch)?;
        #[cfg(test)]
        crate::recovery_tests::crash_at("after");
        if let Some(table) = promoted {
            self.dictionary.cache_table(&branch.scope, &table);
        }
        base.overlay.publish(commit, pending);
        branch.published.store(Arc::new(Published {
            state,
            overlay: base.overlay.clone(),
        }));
        clock.epoch = commit.0;
        Ok(ActionReceipt {
            commit,
            output: receipt.map(|r| r.output).unwrap_or_default(),
        })
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;
    #[test]
    fn retry_only_head_races_and_stop_at_configured_bound() {
        let max = crate::LocalStorageOptions::default().max_shacl_retries;
        assert_eq!(max, 8);
        let shape = || {
            Some(Error::ConstraintViolations {
                violations: Vec::new(),
            })
        };
        let prior = CommitEpoch(1);
        let next = CommitEpoch(2);
        let mut retries = 0;
        for i in 0..max {
            assert!(!accept_candidate(prior, next, None, shape(), &mut retries, max).unwrap());
            assert_eq!(retries, i + 1);
        }
        assert!(matches!(
            accept_candidate(prior, next, None, None, &mut retries, max),
            Err(Error::Conflict { .. })
        ));
        assert!(matches!(
            accept_candidate(prior, prior, None, shape(), &mut 0, max),
            Err(Error::ConstraintViolations { .. })
        ));
        assert!(matches!(
            accept_candidate(prior, next, None, shape(), &mut 0, 0),
            Err(Error::Conflict { .. })
        ));
        assert!(matches!(
            accept_candidate(prior, next, Some(prior), None, &mut 0, max),
            Err(Error::Conflict { .. })
        ));
        assert!(shape_result(Err(Error::PermissionDenied)).is_err());
        assert!(shape_result(Err(crate::corrupt("bad checksum"))).is_err());
        assert!(shape_result(Err(invalid("budget", "iteration bound"))).is_err());
    }
}
