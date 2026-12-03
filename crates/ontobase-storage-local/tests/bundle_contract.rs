//! An independent in-memory plugin exercises the staged transfer contract through dyn StorageBackend.
use futures_executor::block_on;
use ontobase_traits::*;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

const LIMITS: BundleLimits = BundleLimits {
    max_objects: 32,
    max_bytes: 1 << 20,
    max_chunk_bytes: 128,
};
type Hash = [u8; 32];
fn bad() -> Error {
    Error::InvalidInput {
        field: "bundle",
        reason: "invalid fixture transfer".into(),
    }
}
fn hash(bytes: &[u8]) -> Hash {
    *blake3::hash(bytes).as_bytes()
}
fn version(name: &str, generation: u64, head: u64) -> BranchVersion {
    BranchVersion {
        branch: BranchName {
            tenant: TenantId(1),
            name: name.into(),
        },
        generation,
        head: CommitEpoch(head),
        schema: SchemaEpoch(2),
    }
}

struct Mem {
    manifest: BundleManifest,
    source: BTreeMap<Hash, Bytes>,
    target: Mutex<Target>,
}
struct Target {
    version: BranchVersion,
    staged: BTreeMap<Hash, Vec<u8>>,
    staged_root: Option<Hash>,
    published: Option<Publication>,
}
struct Publication {
    digest: Hash,
    prior: BranchVersion,
    snapshot: SemanticSnapshot,
    objects: BTreeMap<Hash, Bytes>,
}
fn coverage(m: &BundleManifest) -> Vec<u8> {
    let mut b = m.source.head.0.to_be_bytes().to_vec();
    b.extend(m.source.schema.0.to_be_bytes());
    b.extend(m.segment_checkpoint.0.to_be_bytes());
    b.extend(m.rules);
    b
}
impl Mem {
    fn new() -> Self {
        let source = version("source", 11, 5);
        let mut m = BundleManifest {
            source: source.clone(),
            rules: [3; 32],
            segment_checkpoint: CommitEpoch(3),
            root: [0; 32],
            objects: vec![],
        };
        let mut content = BTreeMap::new();
        let mut put = |kind, bytes: Bytes| {
            let digest = hash(&bytes);
            let object = BundleObject {
                kind,
                digest,
                length: bytes.len() as u64,
                references: vec![],
            };
            content.insert(digest, bytes);
            object
        };
        let node = |n| NodeId::Entity(ontobase_id::EntityId::new(1, n).unwrap());
        let edge = FactRecord {
            handle: FactHandle {
                tenant: source.branch.tenant,
                id: FactId::new(1, 1).unwrap(),
                kind: FactKind::Stated,
                namespace: "graph".into(),
                trust: TrustTier::UserDirect,
                policy_tags: Default::default(),
            },
            subject: node(1),
            predicate: PredId::new(9),
            object: EncodedValue::node(node(2)),
            valid: ValidInterval::ALL,
            confidence: Confidence::ONE,
            props_ref: None,
        };
        for local in [node(1), node(2)] {
            let seg = ontobase_segment::encode_segment(
                source.branch.tenant,
                &[(local, true)],
                std::slice::from_ref(&edge),
            )
            .unwrap();
            m.objects.push(put(
                BundleObjectKind::Segment {
                    id: seg.id,
                    node_count: seg.node_count,
                },
                seg.contents,
            ));
        }
        for (i, kind) in [
            BundleObjectKind::Dictionary,
            BundleObjectKind::Properties,
            BundleObjectKind::Bitemporal,
            BundleObjectKind::DeltaJournal,
            BundleObjectKind::ReasoningRecovery,
            BundleObjectKind::Ontology,
        ]
        .into_iter()
        .enumerate()
        {
            let mut bytes = coverage(&m);
            bytes.push(i as u8);
            m.objects.push(put(kind, bytes.into()));
        }
        let references = m.objects.iter().map(|o| o.digest).collect();
        m.objects.push(BundleObject {
            kind: BundleObjectKind::Manifest,
            digest: m.root,
            length: 0,
            references,
        });
        let root = m.root_contents(LIMITS).unwrap();
        let digest = hash(&root);
        m.root = digest;
        let object = m.objects.last_mut().unwrap();
        object.digest = digest;
        object.length = root.len() as u64;
        content.insert(digest, root);
        Self {
            manifest: m,
            source: content,
            target: Mutex::new(Target {
                version: version("target", 20, 15),
                staged: BTreeMap::new(),
                staged_root: None,
                published: None,
            }),
        }
    }
}

#[async_trait]
impl StorageBackend for Mem {
    async fn export_bundle(
        &self,
        source: &BranchVersion,
        limits: BundleLimits,
    ) -> Result<BundleManifest> {
        if *source != self.manifest.source {
            return Err(Error::Fenced);
        }
        self.manifest.validate(limits)?;
        Ok(self.manifest.clone())
    }
    async fn read_bundle_chunk(
        &self,
        source: &BranchVersion,
        object: &BundleObject,
        offset: u64,
        length: u32,
    ) -> Result<Bytes> {
        if *source != self.manifest.source || !self.manifest.objects.contains(object) {
            return Err(Error::PermissionDenied);
        }
        let end = offset
            .checked_add(length.into())
            .filter(|n| *n <= object.length)
            .ok_or_else(bad)?;
        if length > LIMITS.max_chunk_bytes {
            return Err(bad());
        }
        Ok(self.source[&object.digest].slice(offset as usize..end as usize))
    }
    async fn stage_bundle_chunk(
        &self,
        target: &BranchVersion,
        m: &BundleManifest,
        c: BundleChunk,
        limits: BundleLimits,
    ) -> Result<()> {
        m.verify_root(limits, hash)?;
        let mut state = self.target.lock().unwrap();
        if state.version != *target {
            return Err(Error::Fenced);
        }
        if state.version.branch.tenant != m.source.branch.tenant {
            return Err(Error::PermissionDenied);
        }
        if state.staged_root.is_some_and(|old| old != m.root) {
            return Err(bad());
        }
        let object = m
            .objects
            .iter()
            .find(|o| o.digest == c.digest)
            .ok_or_else(bad)?;
        let end = c.offset.checked_add(c.bytes.len() as u64).ok_or_else(bad)?;
        if end > object.length || c.bytes.len() > limits.max_chunk_bytes as usize {
            return Err(bad());
        }
        let bytes = state.staged.entry(c.digest).or_default();
        if c.offset == bytes.len() as u64 {
            bytes.extend_from_slice(&c.bytes)
        } else if bytes.get(c.offset as usize..end as usize) != Some(&c.bytes) {
            return Err(bad());
        }
        state.staged_root = Some(m.root);
        Ok(())
    }
    async fn import_bundle(
        &self,
        target: &BranchVersion,
        m: &BundleManifest,
        limits: BundleLimits,
    ) -> Result<SemanticSnapshot> {
        m.verify_root(limits, hash)?;
        let mut state = self.target.lock().unwrap();
        if let Some(publication) = &state.published
            && publication.digest == m.root
            && &publication.prior == target
        {
            return Ok(publication.snapshot.clone());
        }
        if state.version != *target {
            return Err(Error::Conflict {
                expected: target.head,
                actual: state.version.head,
            });
        }
        if target.branch.tenant != m.source.branch.tenant {
            return Err(Error::PermissionDenied);
        }
        let mut segments = Vec::new();
        let mut objects = BTreeMap::new();
        for o in &m.objects {
            let bytes = state.staged.get(&o.digest).ok_or_else(bad)?;
            if bytes.len() as u64 != o.length || hash(bytes) != o.digest {
                return Err(bad());
            }
            let data = Bytes::copy_from_slice(bytes);
            match o.kind {
                BundleObjectKind::Segment { id, node_count } => {
                    let seg = UnifiedSegment {
                        id,
                        node_count,
                        contents: data.clone(),
                    };
                    let header = ontobase_segment::inspect(&seg.contents).map_err(|_| bad())?;
                    if header.tenant != target.branch.tenant {
                        return Err(Error::PermissionDenied);
                    }
                    ontobase_segment::verify(&seg).map_err(|_| bad())?;
                    segments.push(seg);
                }
                BundleObjectKind::Manifest => {
                    if data != m.root_contents(limits)? {
                        return Err(bad());
                    }
                }
                _ => {
                    if !bytes.starts_with(&coverage(m)) {
                        return Err(bad());
                    }
                }
            }
            objects.insert(o.digest, data);
        }
        ontobase_segment::verify_graph_set(&segments).map_err(|_| bad())?;
        let snapshot = SemanticSnapshot {
            branch: target.branch.clone(),
            commit: CommitEpoch(target.head.0.checked_add(1).ok_or_else(bad)?),
            schema: m.source.schema,
            segment_checkpoint: m.segment_checkpoint,
            segments: segments.iter().map(|s| s.id).collect(),
            lake: None,
        };
        state.version.head = snapshot.commit;
        state.version.schema = snapshot.schema;
        state.published = Some(Publication {
            digest: m.root,
            prior: target.clone(),
            snapshot: snapshot.clone(),
            objects,
        });
        state.staged.clear();
        state.staged_root = None;
        Ok(snapshot)
    }
    async fn apply_batch(&self, _: WriteBatch, _: WriteOptions) -> Result<CommitEpoch> {
        Err(bad())
    }
    async fn scan_spo(&self, _: SpoRange, _: SnapshotView) -> Result<FactStream> {
        Err(bad())
    }
    async fn scan_pos(&self, _: PosRange, _: SnapshotView) -> Result<FactStream> {
        Err(bad())
    }
    async fn scan_osp(&self, _: OspRange, _: SnapshotView) -> Result<FactStream> {
        Err(bad())
    }
    async fn read_property(
        &self,
        _: PropsRef,
        _: PredId,
        _: SnapshotView,
    ) -> Result<Option<Bytes>> {
        Err(bad())
    }
    async fn intern_text(&self, _: &BranchName, _: &str) -> Result<u64> {
        Err(bad())
    }
    async fn resolve_text(&self, _: &BranchName, _: u64) -> Result<String> {
        Err(bad())
    }
    async fn open_segment(&self, _: SegmentId) -> Result<Arc<UnifiedSegment>> {
        Err(bad())
    }
    async fn l0_delta_overlay(&self, _: SnapshotView) -> Result<Arc<DeltaAdjacencyView>> {
        Err(bad())
    }
}
#[test]
fn independent_chunked_transfer_requires_complete_verified_closure_and_atomic_expected_head() {
    block_on(async {
        for (corrupt, missing_peer) in [(false, false), (true, false), (false, true)] {
            let mut mem = Mem::new();
            if missing_peer {
                let m = &mut mem.manifest;
                let missing = m.objects.remove(1);
                let root = m.objects.last_mut().unwrap();
                root.references.retain(|id| *id != missing.digest);
                mem.source.remove(&m.root);
                let bytes = m.root_contents(LIMITS).unwrap();
                m.root = hash(&bytes);
                let root = m.objects.last_mut().unwrap();
                root.digest = m.root;
                root.length = bytes.len() as u64;
                mem.source.insert(m.root, bytes);
            }
            let io: &dyn StorageBackend = &mem;
            let source = mem.manifest.source.clone();
            let target = mem.target.lock().unwrap().version.clone();
            let manifest = io.export_bundle(&source, LIMITS).await.unwrap();
            assert!(
                manifest
                    .validate(BundleLimits {
                        max_bytes: 63,
                        ..LIMITS
                    })
                    .is_err()
            );
            let mut missing = manifest.clone();
            missing.objects.remove(1);
            assert!(missing.validate(LIMITS).is_err());
            let mut forged = manifest.clone();
            forged.rules[0] ^= 1;
            assert!(io.import_bundle(&target, &forged, LIMITS).await.is_err());
            for o in &manifest.objects {
                assert!(io.import_bundle(&target, &manifest, LIMITS).await.is_err());
                assert!(mem.target.lock().unwrap().published.is_none());
                let mut offset = 0;
                while offset < o.length {
                    let length = (o.length - offset).min(128) as u32;
                    let mut bytes = io
                        .read_bundle_chunk(&source, o, offset, length)
                        .await
                        .unwrap();
                    if corrupt && offset == 0 && o.kind == BundleObjectKind::Dictionary {
                        let mut x = bytes.to_vec();
                        x[0] ^= 1;
                        bytes = x.into();
                    }
                    let chunk = BundleChunk {
                        digest: o.digest,
                        offset,
                        bytes,
                    };
                    io.stage_bundle_chunk(&target, &manifest, chunk.clone(), LIMITS)
                        .await
                        .unwrap();
                    io.stage_bundle_chunk(&target, &manifest, chunk, LIMITS)
                        .await
                        .unwrap();
                    offset += length as u64;
                }
            }
            let stale = BranchVersion {
                head: CommitEpoch(0),
                ..target.clone()
            };
            assert!(matches!(
                io.import_bundle(&stale, &manifest, LIMITS).await,
                Err(Error::Conflict { .. })
            ));
            if corrupt || missing_peer {
                assert!(io.import_bundle(&target, &manifest, LIMITS).await.is_err());
                assert!(mem.target.lock().unwrap().published.is_none());
            } else {
                let s = io.import_bundle(&target, &manifest, LIMITS).await.unwrap();
                let mut wrong_length = manifest.clone();
                wrong_length
                    .objects
                    .iter_mut()
                    .find(|o| o.kind == BundleObjectKind::Manifest)
                    .unwrap()
                    .length += 1;
                assert!(
                    io.import_bundle(&target, &wrong_length, LIMITS)
                        .await
                        .is_err()
                );
                assert_eq!(
                    s.commit,
                    io.import_bundle(&target, &manifest, LIMITS)
                        .await
                        .unwrap()
                        .commit
                );
                assert_eq!(
                    mem.target
                        .lock()
                        .unwrap()
                        .published
                        .as_ref()
                        .unwrap()
                        .objects,
                    mem.source
                );
            }
        }
    })
}
