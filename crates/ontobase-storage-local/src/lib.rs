//! Fjall-backed bitemporal storage for the open-source runtime.
#![deny(unsafe_code)]

mod action;
mod bundle;
pub use bundle::RawInputDirectory;
mod catalog;
mod catalog_diff;
pub mod compaction;
mod dictionary;
mod index;
mod journal;
pub(crate) mod lake;
mod lifecycle;
mod manifest;
mod media;
mod media_wal;
mod memory;
#[cfg(test)]
mod memory_tests;
mod ontology;
mod overlay;
mod props;
mod rdf;
#[cfg(test)]
mod rdf_tests;
mod reasoning;
#[cfg(test)]
mod reasoning_tests;
mod record;
#[cfg(test)]
mod recovery_tests;
mod segment_files;
mod storage;
#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod test_common;
pub mod warm;

use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};

use arc_swap::ArcSwap;
use fjall::{Database, Keyspace, KeyspaceCreateOptions, OwnedWriteBatch as Batch, PersistMode};
use ontobase_traits::*;

use crate::{dictionary::DictionaryStore, index::Indexes, overlay::Overlay};

fn invalid(field: &'static str, reason: impl Into<String>) -> Error {
    Error::InvalidInput {
        field,
        reason: reason.into(),
    }
}
fn backend(
    operation: &'static str,
    source: impl std::error::Error + Send + Sync + 'static,
) -> Error {
    Error::Backend {
        operation,
        source: Box::new(source),
    }
}
fn corrupt(reason: impl Into<String>) -> Error {
    backend(
        "decode local storage",
        std::io::Error::new(std::io::ErrorKind::InvalidData, reason.into()),
    )
}
fn missing(kind: &'static str, key: impl Into<String>) -> Error {
    Error::NotFound {
        kind,
        key: key.into(),
    }
}

#[derive(Default)]
struct Clock {
    epoch: u64,
    branch_id: u64,
    leases: HashMap<[u8; 10], (WriteLease, std::time::Instant)>,
}
struct Branch {
    scope: [u8; 10],
    retired: std::sync::atomic::AtomicBool,
    published: ArcSwap<Published>,
}
struct Published {
    state: SemanticSnapshot,
    overlay: Arc<Overlay>,
}

#[derive(Debug, Copy, Clone)]
pub struct LocalStorageOptions {
    /// Revalidations following the initial SHACL check when another writer wins.
    pub max_shacl_retries: u32,
}

impl Default for LocalStorageOptions {
    fn default() -> Self {
        Self {
            max_shacl_retries: 8,
        }
    }
}

/// Atomic WAL commits are serialized. Readers pin a published manifest and
/// access only immutable fact versions at or below its transaction epoch.
pub struct LocalStorage {
    db: Database,
    lake_dir: std::path::PathBuf,
    lake_publications: Keyspace,
    bundle_io: Keyspace,
    bundle_streams: Keyspace,
    bundle_dir: std::path::PathBuf,
    compaction_index: Keyspace,
    settings: Keyspace,
    indexes: Indexes,
    rdf_indexes: Indexes,
    rdf_receipts: Keyspace,
    rdf_journal: Keyspace,
    scoped_liveness: Keyspace,
    rdf_rows: Keyspace,
    properties: Keyspace,
    dictionary: DictionaryStore,
    names: Keyspace,
    fences: Keyspace,
    history: Keyspace,
    journal: Keyspace,
    media_journal: Keyspace,
    action_receipts: Keyspace,
    action_ids: Keyspace,
    extraction_origins: Keyspace,
    memory_slots: Keyspace,
    memory_receipts: Keyspace,
    memory_checkpoints: Keyspace,
    memory_dependents: Keyspace,
    inference: Keyspace,
    options: LocalStorageOptions,
    schemas: Keyspace,
    segments: segment_files::SegmentFiles,
    models: Keyspace,
    compiled: crossbeam_skiplist::SkipMap<
        (TenantId, SchemaEpoch),
        Arc<ontobase_metamodel::CompiledOntology>,
    >,
    pos: BTreeSet<PredId>,
    branches: ArcSwap<HashMap<BranchName, Arc<Branch>>>,
    writer: Mutex<Clock>,
}

impl LocalStorage {
    /// On reopen the supplied POS predicate set must match the durable set.
    pub fn open(
        path: impl AsRef<Path>,
        pos_predicates: impl IntoIterator<Item = PredId>,
    ) -> Result<Self> {
        Self::open_with_options(path, pos_predicates, LocalStorageOptions::default())
    }

    pub fn open_with_options(
        path: impl AsRef<Path>,
        pos_predicates: impl IntoIterator<Item = PredId>,
        options: LocalStorageOptions,
    ) -> Result<Self> {
        let path = path.as_ref();
        let db = Database::builder(path)
            .open()
            .map_err(|e| backend("open local storage", e))?;
        let partition = |name: &str| {
            db.keyspace(name, KeyspaceCreateOptions::default)
                .map_err(|e| backend("open keyspace", e))
        };
        let meta = partition("settings")?;
        let pos: BTreeSet<PredId> = pos_predicates.into_iter().collect();
        if pos.len() > (u32::MAX as usize - 1) / 4 {
            return Err(invalid(
                "pos_predicates",
                "configuration exceeds the on-disk size limit",
            ));
        }
        let mut config = vec![1]; // physical format version, followed by sorted 4B PredIds
        for p in &pos {
            config.extend(p.to_be_bytes());
        }
        match meta
            .get("format-pos")
            .map_err(|e| backend("read POS configuration", e))?
        {
            Some(stored)
                if !matches!(stored.first(), Some(1..=3)) || stored.get(1..) != config.get(1..) =>
            {
                return Err(invalid(
                    "pos_predicates",
                    "configuration differs from the durable index definition",
                ));
            }
            None => {
                let mut batch = db.batch().durability(Some(PersistMode::SyncAll));
                batch.insert(&meta, "format-pos", config);
                persist(batch)?;
            }
            _ => {}
        }
        let indexes = Indexes::open(&db, false)?;
        let rdf_indexes = Indexes::open(&db, true)?;
        let scoped_liveness = partition("node-versions-by-id")?;
        let media_journal = partition("media-journal-v1")?;
        let names = partition("branches")?;
        let history = partition("manifests")?;
        let dictionary = DictionaryStore::new(partition("dictionary")?);
        let mut branches = HashMap::new();
        let mut clock = Clock::default();
        for entry in names.iter() {
            let (key, value) = entry
                .into_inner()
                .map_err(|e| backend("recover branch", e))?;
            let (t, n) = key
                .split_at_checked(2)
                .ok_or_else(|| corrupt("invalid branch key"))?;
            let tenant = TenantId(u16::from_be_bytes(
                t.try_into().map_err(|_| corrupt("invalid tenant"))?,
            ));
            let name = std::str::from_utf8(n).map_err(|_| corrupt("invalid branch name"))?;
            let (id, retired) = lifecycle::decode_name(&value)?;
            let branch = BranchName {
                tenant,
                name: name.into(),
            };
            let scope = scope(tenant, id);
            let state = manifest::at(&history, &scope, &branch, CommitEpoch(u64::MAX))?;
            dictionary.validate(&scope)?;
            rdf::backfill_liveness(&db, &scoped_liveness, &media_journal, &scope, state.commit)?;
            indexes.backfill_scopes(&scope, state.commit)?;
            rdf_indexes.backfill_scopes(&scope, state.commit)?;
            let overlay = Overlay::recover(
                &indexes,
                &db.snapshot(),
                &scope,
                state.segment_checkpoint,
                state.commit,
            )?;
            clock.epoch = clock.epoch.max(state.commit.0);
            clock.branch_id = clock.branch_id.max(id);
            let restored = Branch::new(scope, state, overlay);
            restored
                .retired
                .store(retired, std::sync::atomic::Ordering::Release);
            branches.insert(branch, Arc::new(restored));
        }
        Ok(Self {
            bundle_io: partition("bundle-transfers-v1")?,
            bundle_streams: partition("bundle-input-partitions-v1")?,
            bundle_dir: path.join("bundle-objects"),
            options,
            settings: meta,
            lake_dir: path.join("lake"),
            lake_publications: partition("lake-publications-v1")?,
            compaction_index: partition("compaction-index-v1")?,
            journal: partition("change-journal-v1")?,
            media_journal,
            scoped_liveness,
            inference: partition("inference-v1")?,
            properties: partition("properties")?,
            schemas: partition("schemas")?,
            segments: segment_files::SegmentFiles::new(
                path.join("segments"),
                partition("segment-receipts")?,
                partition("segments")?,
            )?,
            models: partition("ontology-models")?,
            action_receipts: partition("action-receipts")?,
            action_ids: partition("action-fact-identities")?,
            extraction_origins: partition("extraction-origins")?,
            rdf_indexes,
            rdf_receipts: partition("rdf-receipts")?,
            rdf_journal: partition("rdf-member-journal")?,
            rdf_rows: partition("rdf-member-versions")?,
            memory_slots: partition("memory-slot-v1")?,
            memory_receipts: partition("memory-receipts-v1")?,
            memory_checkpoints: partition("memory-checkpoints-v1")?,
            memory_dependents: partition("memory-dependents-v1")?,
            compiled: Default::default(),
            fences: partition("write-fences-v1")?,
            db,
            indexes,
            names,
            history,
            dictionary,
            pos,
            branches: ArcSwap::from_pointee(branches),
            writer: Mutex::new(clock),
        })
    }

    fn writer(&self) -> Result<MutexGuard<'_, Clock>> {
        self.writer
            .lock()
            .map_err(|_| corrupt("local writer lock poisoned"))
    }
    fn batch(&self) -> Batch {
        self.db.batch().durability(Some(PersistMode::SyncAll))
    }
    fn branch(&self, name: &BranchName) -> Result<Arc<Branch>> {
        self.branches
            .load()
            .get(name)
            .cloned()
            .ok_or_else(|| missing("branch", name.name.to_string()))
    }
    fn pin(&self, name: &BranchName, commit: CommitEpoch) -> Result<(Arc<Branch>, Arc<Published>)> {
        let branch = self.branch(name)?;
        let published = branch.published.load_full();
        if commit > published.state.commit {
            return Err(invalid("commit", "snapshot exceeds the branch head"));
        }
        Ok((branch, published))
    }
    fn stage_manifest(
        &self,
        batch: &mut Batch,
        scope: &[u8; 10],
        state: &SemanticSnapshot,
    ) -> Result<()> {
        self.stage_manifest_delta(batch, scope, state, journal::EMPTY)
    }
    fn stage_manifest_delta(
        &self,
        batch: &mut Batch,
        scope: &[u8; 10],
        state: &SemanticSnapshot,
        delta: &[u8],
    ) -> Result<()> {
        if state.segments.len() > compaction::MAX_SEGMENTS {
            return Err(invalid(
                "segments",
                "branch manifest exceeds eight active segments",
            ));
        }
        let value = manifest::encode(state)?;
        self.indexes.mark_scopes(batch, scope, state.commit);
        self.rdf_indexes.mark_scopes(batch, scope, state.commit);
        check_value_size("manifest", value.len())?;
        check_value_size("change journal", delta.len())?;
        batch.insert(
            &self.journal,
            manifest::history_key(scope, state.commit),
            delta,
        );
        batch.insert(
            &self.history,
            manifest::history_key(scope, state.commit),
            value,
        );
        Ok(())
    }

    /// Bootstrap the tenant's main branch at epoch zero. Repeated calls return its existing name.
    pub fn ensure_main(&self, tenant: TenantId) -> Result<BranchName> {
        let branch = BranchName {
            tenant,
            name: "main".into(),
        };
        let mut clock = self.writer()?;
        if !self.branches.load().contains_key(&branch) {
            let id = clock
                .branch_id
                .checked_add(1)
                .ok_or_else(|| invalid("branch", "ID exhausted"))?;
            let scope = scope(tenant, id);
            let state = SemanticSnapshot {
                branch: branch.clone(),
                commit: CommitEpoch(0),
                schema: SchemaEpoch(0),
                segment_checkpoint: CommitEpoch(0),
                segments: Arc::from([]),
                lake: None,
            };
            let mut batch = self.batch();
            self.stage_manifest(&mut batch, &scope, &state)?;
            batch.insert(&self.action_ids, scope.as_slice(), [1].as_slice());
            batch.insert(
                &self.inference,
                [scope.as_slice(), b"S"].concat(),
                [1u8].as_slice(),
            );
            self.publish_branch(
                batch,
                id,
                Branch::new(scope, state, Overlay::new(CommitEpoch(0))),
                &mut clock,
            )?;
        }
        Ok(branch)
    }

    fn publish_branch(
        &self,
        mut batch: Batch,
        id: u64,
        branch: Branch,
        clock: &mut Clock,
    ) -> Result<()> {
        let name = branch.published.load().state.branch.clone();
        let key = [name.tenant.0.to_be_bytes().as_slice(), name.name.as_bytes()].concat();
        batch.insert(&self.names, key, id.to_be_bytes().as_slice());
        persist(batch)?;
        clock.branch_id = id;
        let mut updated = (**self.branches.load()).clone();
        updated.insert(name, Arc::new(branch));
        self.branches.store(Arc::new(updated));
        Ok(())
    }

    /// Persist the first FSST symbol table using an explicitly supplied corpus.
    pub fn train_dictionary(&self, name: &BranchName, samples: &[&str]) -> Result<()> {
        let _guard = self.writer()?;
        self.dictionary
            .train(&self.db, &self.active_branch(name)?.scope, samples)
    }
}

impl Branch {
    fn new(scope: [u8; 10], state: SemanticSnapshot, overlay: Overlay) -> Self {
        Self {
            scope,
            retired: Default::default(),
            published: ArcSwap::from_pointee(Published {
                state,
                overlay: Arc::new(overlay),
            }),
        }
    }
}

fn scope(tenant: TenantId, id: u64) -> [u8; 10] {
    let mut scope = [0; 10];
    scope[..2].copy_from_slice(&tenant.0.to_be_bytes());
    scope[2..].copy_from_slice(&id.to_be_bytes());
    scope
}
fn persist(batch: Batch) -> Result<()> {
    batch.commit().map_err(|e| backend("sync WAL batch", e))
}
fn check_value_size(field: &'static str, size: usize) -> Result<()> {
    u32::try_from(size)
        .map(|_| ())
        .map_err(|_| invalid(field, "exceeds the on-disk value size limit"))
}
fn check_head(expected: CommitEpoch, actual: CommitEpoch) -> Result<()> {
    if expected != actual {
        Err(Error::Conflict { expected, actual })
    } else {
        Ok(())
    }
}
