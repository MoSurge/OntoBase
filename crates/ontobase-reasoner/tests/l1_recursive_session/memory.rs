//! A downstream backend with one committed transaction and atomic publication.
//! A fault before the first publication becomes durable must allow a clean retry.
use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

struct MemoryBackend {
    snapshot: SemanticSnapshot,
    source: StatedCommit,
    ontology: Bytes,
    attempts: AtomicUsize,
    stall_read: AtomicBool,
    stall_journal: AtomicBool,
    active_journal: AtomicUsize,
    published: Mutex<Option<(EntailedCheckpoint, Vec<FactChange>)>>,
}

#[async_trait]
impl CatalogControlPlane for MemoryBackend {
    async fn read_manifest(
        &self,
        branch: &BranchName,
        at: Option<CommitEpoch>,
    ) -> Result<SemanticSnapshot> {
        assert_eq!(branch, &self.snapshot.branch);
        assert!(at.is_none_or(|e| e >= self.snapshot.commit));
        Ok(self.snapshot.clone())
    }
    async fn read_ontology(&self, tenant: TenantId, epoch: SchemaEpoch) -> Result<Option<Bytes>> {
        assert_eq!((tenant, epoch), (TENANT, self.source.schema));
        Ok(Some(self.ontology.clone()))
    }
    fn current_tbox(&self, _: TenantId, _: &BranchName) -> Result<Arc<ImmutableTBox>> {
        panic!("unexpected legacy TBox lookup")
    }
    async fn commit_manifest(&self, _: ManifestDelta) -> Result<SemanticSnapshot> {
        panic!("inference must not advance the source epoch")
    }
    async fn create_branch(&self, _: &BranchName, _: &BranchName) -> Result<BranchMeta> {
        panic!("unexpected branch creation")
    }
}

#[async_trait]
impl StorageBackend for MemoryBackend {
    async fn next_stated_commit(
        &self,
        branch: &BranchName,
        after: Option<CommitEpoch>,
        through: CommitEpoch,
    ) -> Result<Option<StatedCommit>> {
        assert_eq!(branch, &self.snapshot.branch);
        if self.stall_journal.load(Ordering::Acquire) {
            struct Active<'a>(&'a AtomicUsize);
            impl Drop for Active<'_> {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::Release);
                }
            }
            self.active_journal.fetch_add(1, Ordering::Release);
            let _active = Active(&self.active_journal);
            std::future::pending::<()>().await;
        }
        Ok(
            (after.is_none_or(|e| e < self.source.epoch) && self.source.epoch <= through)
                .then(|| self.source.clone()),
        )
    }
    async fn entailed_checkpoint(
        &self,
        branch: &BranchName,
        at: Option<CommitEpoch>,
    ) -> Result<Option<EntailedCheckpoint>> {
        assert_eq!(branch, &self.snapshot.branch);
        if self.stall_read.load(Ordering::Acquire) {
            std::future::pending::<()>().await;
        }
        Ok(self
            .published
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(c, _)| at.is_none_or(|e| c.epoch <= e))
            .map(|(c, _)| c.clone()))
    }
    async fn publish_entailed(
        &self,
        branch: &BranchName,
        expected: Option<CommitEpoch>,
        checkpoint: EntailedCheckpoint,
        changes: Vec<FactChange>,
    ) -> Result<()> {
        assert_eq!(branch, &self.snapshot.branch);
        assert_eq!(expected, None);
        assert_eq!(checkpoint.epoch, self.source.epoch);
        assert_eq!(changes.len(), 2);
        assert!(
            changes
                .iter()
                .all(|c| c.kind == ChangeKind::Insert && c.fact.handle.kind == FactKind::Inferred)
        );
        let mut published = self.published.lock().unwrap();
        assert!(published.is_none());
        if self.attempts.fetch_add(1, Ordering::Relaxed) == 0 {
            return Err(Error::Backend {
                operation: "publish",
                source: std::io::Error::other("simulated failed write").into(),
            });
        }
        *published = Some((checkpoint, changes));
        Ok(())
    }
    async fn apply_batch(&self, _: WriteBatch, _: WriteOptions) -> Result<CommitEpoch> {
        panic!("inference must not perform a Stated write")
    }
    async fn scan_spo(&self, _: SpoRange, _: SnapshotView) -> Result<FactStream> {
        panic!("the source journal covers this transaction")
    }
    async fn scan_pos(&self, _: PosRange, _: SnapshotView) -> Result<FactStream> {
        panic!("unexpected POS lookup")
    }
    async fn scan_osp(&self, _: OspRange, _: SnapshotView) -> Result<FactStream> {
        panic!("unexpected OSP lookup")
    }
    async fn read_property(
        &self,
        _: PropsRef,
        _: PredId,
        _: SnapshotView,
    ) -> Result<Option<Bytes>> {
        panic!("unexpected property lookup")
    }
    async fn intern_text(&self, _: &BranchName, _: &str) -> Result<u64> {
        panic!("unexpected dictionary insertion")
    }
    async fn resolve_text(&self, _: &BranchName, _: u64) -> Result<String> {
        panic!("unexpected dictionary lookup")
    }
    async fn open_segment(&self, _: SegmentId) -> Result<Arc<UnifiedSegment>> {
        panic!("unexpected segment open")
    }
    async fn l0_delta_overlay(&self, _: SnapshotView) -> Result<Arc<DeltaAdjacencyView>> {
        panic!("unexpected overlay lookup")
    }
}

#[test]
fn retry_after_first_publication_failure_reconstructs_the_complete_batch() {
    block_on(async {
        let branch = BranchName {
            tenant: TENANT,
            name: "main".into(),
        };
        let epoch = CommitEpoch(42);
        let schema = SchemaEpoch(1);
        let store = Arc::new(MemoryBackend {
            snapshot: SemanticSnapshot {
                branch: branch.clone(),
                commit: epoch,
                schema,
                segment_checkpoint: CommitEpoch(0),
                segments: Arc::default(),
                lake: None,
            },
            source: StatedCommit {
                epoch,
                schema,
                changes: vec![
                    insert(1, entity(1), TYPE, concept(1), 0, 18),
                    insert(2, entity(1), EDGE, entity(2), 5, 20),
                ],
            },
            ontology: ontology().to_bytes().unwrap().into(),
            attempts: AtomicUsize::new(0),
            stall_read: AtomicBool::new(false),
            stall_journal: AtomicBool::new(false),
            active_journal: AtomicUsize::new(0),
            published: Mutex::new(None),
        });
        let open = || {
            ReasoningSession::open(
                store.clone(),
                store.clone(),
                branch.clone(),
                None,
                rules(),
                Default::default(),
                Default::default(),
            )
        };
        let before = open().await.unwrap();
        store.stall_read.store(true, Ordering::Release);
        assert!(matches!(
            before.wait_entailed(epoch, Duration::from_millis(3)).await,
            Err(Error::Timeout { .. })
        ));
        store.stall_read.store(false, Ordering::Release);
        assert!(matches!(
            before.submit_committed(&branch, epoch).await,
            Err(Error::Backend {
                operation: "publish",
                ..
            })
        ));
        assert!(
            store
                .entailed_checkpoint(&branch, None)
                .await
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            before.wait_entailed(epoch, Duration::ZERO).await,
            Err(Error::Timeout { .. })
        ));
        drop(before);
        let after = open().await.unwrap();
        after.submit_committed(&branch, epoch).await.unwrap();
        assert_eq!(
            after.wait_entailed(epoch, Duration::ZERO).await.unwrap(),
            epoch
        );
        after.submit_committed(&branch, epoch).await.unwrap();
        assert_eq!(store.attempts.load(Ordering::Relaxed), 2);
        let reader = open().await.unwrap();
        store.stall_journal.store(true, Ordering::Release);
        let mode = EntailmentRead::EventualSnapshot;
        let mut pending = Box::pin(reader.pin_query(&store.snapshot, mode, Default::default()));
        let until = std::time::Instant::now() + Duration::from_secs(3);
        while store.active_journal.load(Ordering::Acquire) == 0 {
            assert!(futures_util::poll!(&mut pending).is_pending());
            assert!(std::time::Instant::now() < until);
            std::thread::yield_now();
        }
        drop(pending);
        assert_eq!(store.active_journal.load(Ordering::Acquire), 0);
        assert!(matches!(
            reader
                .pin_query(
                    &store.snapshot,
                    mode,
                    ReasoningBudget {
                        timeout: Duration::from_millis(10),
                        ..Default::default()
                    }
                )
                .await,
            Err(Error::Timeout { .. })
        ));
        assert_eq!(store.active_journal.load(Ordering::Acquire), 0);
        store.stall_journal.store(false, Ordering::Release);
        assert_eq!(
            reader
                .pin_query(&store.snapshot, mode, Default::default())
                .await
                .unwrap()
                .epoch(),
            epoch
        );
        let guard = store.published.lock().unwrap();
        let (checkpoint, changes) = guard.as_ref().unwrap();
        assert_eq!(checkpoint.epoch, epoch);
        assert_eq!(
            changes
                .iter()
                .map(|c| (
                    c.fact.predicate,
                    c.fact.subject,
                    c.fact.valid.start().0,
                    c.fact.valid.end().unwrap().0
                ))
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([
                (PredId::new(RISK), entity(1), 0, 18),
                (PredId::new(RISK), entity(2), 5, 18)
            ])
        );
    });
}
