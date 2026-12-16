//! Archive a frozen authorization domain through the configured plugin boundaries.
use crate::OntoBase;
use futures_util::TryStreamExt;
use ontobase_id::Value;
use ontobase_segment::graph::GraphBudget;
use ontobase_segment::lake::{LakeArchiveIndex, LakeArchiveProvider};
use ontobase_traits::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

fn rules(tree: &ProofNode, out: &mut Vec<Arc<str>>) {
    out.push(tree.rule.clone());
    for premise in &tree.premises {
        if let Evidence::Inferred(child) = premise {
            rules(child, out);
        }
    }
}

impl OntoBase {
    async fn lake_identity(&self, ctx: &AuthContext) -> Result<(BranchVersion, [u8; 32], bool)> {
        if ctx.snapshot.valid_at.is_some() {
            return Err(Error::InvalidInput {
                field: "lake snapshot",
                reason: "requires an all-history view".into(),
            });
        }
        self.security()
            .authorize_catalog(ctx, &ctx.snapshot.branch, CatalogPermission::PublishLake)
            .await?;
        let policy =
            self.security()
                .memory_access_domain(ctx)
                .await?
                .ok_or(Error::Unsupported {
                    operation: "frozen authorization domain",
                })?;
        let mut hash = blake3::Hasher::new_derive_key("OntoBase lake authorization domain v1");
        let schema_grant = self.security().disclose_lake_core_schema(ctx).await?;
        hash.update(&[u8::from(schema_grant)]);
        for part in [ctx.principal.as_bytes(), ctx.namespace.as_bytes(), &policy]
            .into_iter()
            .chain(ctx.policy_tags.iter().map(|t| t.as_bytes()))
        {
            hash.update(&(part.len() as u64).to_be_bytes());
            hash.update(part);
        }
        let mut ver = self.catalog().branch_version(&ctx.snapshot.branch).await?;
        let snapshot = self
            .catalog()
            .read_manifest(&ver.branch, Some(ctx.snapshot.commit))
            .await?;
        if snapshot.commit != ctx.snapshot.commit {
            return Err(Error::Fenced);
        }
        ver.head = snapshot.commit;
        ver.schema = snapshot.schema;
        Ok((ver, *hash.finalize().as_bytes(), schema_grant))
    }
    pub async fn inspect_lake(&self, ctx: &AuthContext) -> Result<LakePublication> {
        let (source, domain) = self.authorize_lake_now(ctx).await?;
        self.catalog().inspect_lake(&source, domain).await
    }
    pub async fn export_lake(
        &self,
        ctx: &AuthContext,
        budget: ReasoningBudget,
    ) -> Result<LakePublication> {
        self.export_lake_controlled(ctx, budget, &ActionControl::new(budget.timeout))
            .await
    }
    pub async fn export_lake_controlled(
        &self,
        ctx: &AuthContext,
        budget: ReasoningBudget,
        control: &ActionControl,
    ) -> Result<LakePublication> {
        control.check()?;
        let identity = self.lake_identity(ctx).await?;
        self.export_projection(ctx, identity, budget, control).await
    }
    /// Bind a trusted approval to the branch incarnation and the complete source snapshot.
    pub async fn export_lake_bound(
        &self,
        ctx: &AuthContext,
        expected: &BranchVersion,
        budget: ReasoningBudget,
        control: &ActionControl,
    ) -> Result<LakePublication> {
        control.check()?;
        let identity = self.lake_identity(ctx).await?;
        if &identity.0 != expected {
            return Err(Error::Fenced);
        }
        self.export_projection(ctx, identity, budget, control).await
    }
    async fn export_projection(
        &self,
        ctx: &AuthContext,
        identity: (BranchVersion, [u8; 32], bool),
        budget: ReasoningBudget,
        control: &ActionControl,
    ) -> Result<LakePublication> {
        let (source, domain, schema_grant) = identity;
        if source != self.catalog().branch_version(&source.branch).await? {
            return Err(Error::Fenced);
        }
        let started = Instant::now();
        let time = || {
            budget
                .timeout
                .checked_sub(started.elapsed())
                .ok_or(Error::Timeout {
                    operation: "export lake",
                    timeout: budget.timeout,
                })
        };
        let graph = GraphBudget {
            max_nodes: budget.max_candidates,
            max_edges: budget.max_candidates,
            max_segments: 8,
        };
        let engine = self.query_engine(Default::default())?;
        let session = engine
            .open(ctx.clone(), EntailmentRead::ReadMyWrites, graph, budget)
            .await?;
        let cp = self
            .storage()
            .entailed_checkpoint(&source.branch, Some(source.head))
            .await?
            .ok_or(Error::NotEntailed {
                requested: source.head,
                available: None,
            })?;
        if cp.epoch != source.head || cp.schema != source.schema {
            return Err(Error::Fenced);
        }
        let model = self
            .catalog()
            .current_tbox(source.branch.tenant, &source.branch)?;
        if model.epoch != source.schema {
            return Err(Error::Fenced);
        }
        let mut physical = Box::pin(session.archive_stated().await?);
        let mut facts = Vec::new();
        let mut actual = BTreeSet::new();
        let mut cuts = BTreeSet::new();
        let mut visits = 0usize;
        let mut bytes = 0usize;
        let mut charge = |n: usize| -> Result<()> {
            control.check()?;
            time()?;
            visits = visits.saturating_add(1);
            bytes = bytes.saturating_add(n);
            if visits > budget.max_candidates || bytes > budget.max_bytes {
                let limit = if bytes > budget.max_bytes {
                    budget.max_bytes
                } else {
                    budget.max_candidates
                };
                return Err(Error::ReasoningBudget {
                    epoch: source.head,
                    stratum: None,
                    rule: None,
                    resource: "lake projection",
                    used: limit.saturating_add(1),
                    limit,
                });
            }
            Ok(())
        };
        while let Some(row) = physical.try_next().await? {
            charge(192)?;
            cuts.insert(row.valid.start());
            cuts.extend(row.valid.end());
            facts.push(LakeFact {
                fact: row,
                proofs: Vec::new(),
            });
        }
        for f in self.storage().inferred_facts(ctx.snapshot.clone()).await? {
            charge(128)?;
            actual.insert((f.handle.id, f.subject, f.predicate, f.object));
        }
        let conclusions = session
            .conclusions(
                &BTreeSet::new(),
                true,
                ReasoningBudget {
                    timeout: time()?,
                    ..budget
                },
            )
            .await?;
        let mut observed = BTreeSet::new();
        for row in conclusions {
            if !actual.contains(&(row.handle.id, row.subject, row.predicate, row.object))
                || !observed.insert((row.handle.id, row.valid.start(), row.valid.end()))
            {
                continue;
            }
            let mut starts = vec![row.valid.start()];
            starts.extend(
                cuts.range((
                    Bound::Excluded(row.valid.start()),
                    row.valid.end().map_or(Bound::Unbounded, Bound::Excluded),
                ))
                .copied(),
            );
            for (i, &start) in starts.iter().enumerate() {
                charge(256)?;
                let valid =
                    ValidInterval::new(start, starts.get(i + 1).copied().or(row.valid.end()))?;
                let mut point = ctx.clone();
                point.snapshot.valid_at = Some(start);
                let pinned = engine
                    .open(
                        point,
                        EntailmentRead::ReadMyWrites,
                        graph,
                        ReasoningBudget {
                            timeout: time()?,
                            ..budget
                        },
                    )
                    .await?;
                let goal = ReasoningTriple {
                    subject: row.subject,
                    predicate: row.predicate,
                    object: row.object,
                };
                let Some(expl) = pinned
                    .explain(
                        goal,
                        ExplainOptions {
                            top_k: budget.max_derived,
                            ..Default::default()
                        },
                    )
                    .await?
                else {
                    return Err(Error::Unsupported {
                        operation: "complete lake proof history",
                    });
                };
                if !expl.result.complete {
                    return Err(Error::Unsupported {
                        operation: "complete lake proof projection",
                    });
                }
                let mut proofs = Vec::new();
                for proof in expl.result.proofs {
                    let mut path = Vec::new();
                    rules(&proof.tree, &mut path);
                    charge(128 + path.len() * 32 + proof.leaves.len() * 8)?;
                    proofs.push(LakeProof {
                        rules: path,
                        leaves: proof.leaves,
                        scores: proof.scores,
                        trust: proof.trust,
                    });
                }
                facts.push(LakeFact {
                    fact: FactRecord {
                        valid,
                        ..row.clone()
                    },
                    proofs,
                });
            }
        }
        let visible: BTreeSet<_> = facts.iter().map(|f| f.fact.predicate).collect();
        let raw = self
            .catalog()
            .read_ontology_bounded(&source, budget.max_bytes)
            .await?;
        let mut core = BTreeSet::new();
        if let Some(raw) = raw {
            charge(raw.len())?;
            let model = ontobase_metamodel::OntologyDefinition::from_bytes(&raw).map_err(|_| {
                Error::InvalidInput {
                    field: "lake model",
                    reason: "invalid pinned ontology".into(),
                }
            })?;
            if model.epoch != source.schema.0 {
                return Err(Error::Fenced);
            }
            core.extend(
                model
                    .tbox
                    .core_predicates
                    .into_iter()
                    .map(PredId::new)
                    .filter(|p| schema_grant || visible.contains(p)),
            );
        }
        let columns = model
            .predicates
            .iter()
            .filter(|p| visible.contains(&p.id) || core.contains(&p.id))
            .map(|p| (p.id, p.value_type))
            .collect();
        let mut strings = BTreeMap::new();
        for row in &facts {
            if let Ok(Value::DictRef(id)) = row.fact.object.decode(None)
                && let std::collections::btree_map::Entry::Vacant(slot) = strings.entry(id)
            {
                let s = self
                    .storage()
                    .resolve_text_bounded(&ctx.snapshot, id, budget.max_bytes)
                    .await?;
                charge(s.len())?;
                slot.insert(s);
            }
        }
        if self.lake_identity(ctx).await? != (source.clone(), domain, schema_grant) {
            return Err(Error::Fenced);
        }
        self.catalog()
            .publish_lake(LakeProjection {
                control: control.clone(),
                source,
                domain,
                rules: cp.rules,
                facts,
                strings,
                columns,
                core,
                max_bytes: budget.max_bytes,
            })
            .await
    }
}

const LAKE_PIN_LIMIT: u64 = 256 << 20;
const LAKE_PIN_TTL: Duration = Duration::from_secs(60);

struct PinReservation {
    counter: Arc<AtomicU64>,
    bytes: u64,
}
impl Drop for PinReservation {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

/// Process-local archive lease owned by the issuing host. All access requires
/// the same historical context and fresh, nonempty current policy grants.
///
/// ```compile_fail,E0277
/// use ontobase_runtime::PinnedLakeArchive;
/// let _: Result<PinnedLakeArchive<u64>, _> = serde_json::from_str("{}");
/// ```
pub struct PinnedLakeArchive<V: Sync> {
    host: OntoBase,
    ctx: AuthContext,
    domain: [u8; 32],
    policy: Bytes,
    generation: Arc<AtomicU64>,
    issued: u64,
    reader: Arc<dyn LakeArchiveIndex<Value = V>>,
    expires: Instant,
    _reservation: PinReservation,
}

impl<V: Sync> PinnedLakeArchive<V> {
    async fn check(&self, ctx: &AuthContext) -> Result<()> {
        if Instant::now() >= self.expires {
            return Err(Error::LeaseExpired);
        }
        if self.generation.load(Ordering::Acquire) != self.issued
            || ctx.snapshot != self.ctx.snapshot
            || ctx.principal != self.ctx.principal
            || ctx.namespace != self.ctx.namespace
            || ctx.policy_tags != self.ctx.policy_tags
        {
            return Err(Error::PermissionDenied);
        }
        let (source, domain) = self.host.authorize_lake_now(ctx).await?;
        if source != self.reader.publication().source
            || domain != self.domain
            || self
                .host
                .security()
                .memory_access_domain(ctx)
                .await?
                .as_ref()
                != Some(&self.policy)
            || self.generation.load(Ordering::Acquire) != self.issued
        {
            return Err(Error::PermissionDenied);
        }
        if Instant::now() >= self.expires {
            return Err(Error::LeaseExpired);
        }
        Ok(())
    }

    /// A positive result still requires a check against the same snapshot.
    pub async fn might_match(
        &self,
        ctx: &AuthContext,
        table: &str,
        field: i32,
        overflow_predicate: Option<u32>,
        value: &V,
    ) -> Result<bool> {
        self.check(ctx).await?;
        let result = self
            .reader
            .might_match(table, field, overflow_predicate, value)?;
        self.check(ctx).await?;
        Ok(result)
    }
}

impl OntoBase {
    /// Extend the injected catalog with its typed, immutable field codec.
    /// The catalog must be the same allocation supplied to OntoBaseBuilder.
    /// The trusted host increments the shared generation before changing any
    /// grant (including revocation followed by regrant), without reusing a value.
    /// The security evaluator must also expose a nonempty effective domain.
    pub async fn pin_lake_archive<P: LakeArchiveProvider + 'static>(
        &self,
        ctx: &AuthContext,
        catalog: &Arc<P>,
        limits: BundleLimits,
        ttl: Duration,
        generation: Arc<AtomicU64>,
    ) -> Result<PinnedLakeArchive<P::Value>> {
        let plugin: Arc<dyn CatalogControlPlane> = catalog.clone();
        if !Arc::ptr_eq(&plugin, &self.plugins.catalog) {
            return Err(Error::PermissionDenied);
        }
        let invalid = || Error::InvalidInput {
            field: "lake pin",
            reason: "invalid lifetime or archive budget".into(),
        };
        if ttl.is_zero()
            || ttl > LAKE_PIN_TTL
            || limits.max_chunk_bytes == 0
            || limits.max_objects == 0
            || limits.max_bytes == 0
        {
            return Err(invalid());
        }
        let expires = Instant::now().checked_add(ttl).ok_or_else(invalid)?;
        let issued = generation.load(Ordering::Acquire);
        let (source, domain) = self.authorize_lake_now(ctx).await?;
        let policy = self
            .security()
            .memory_access_domain(ctx)
            .await?
            .filter(|v| !v.is_empty())
            .ok_or(Error::Unsupported {
                operation: "rotating lake domain",
            })?;
        // Hold the full reservation for the lifetime of the handle. Include
        // inventory/map overhead in addition to the portable byte budget.
        let bytes = limits
            .max_bytes
            .saturating_add((limits.max_objects as u64).saturating_mul(1024))
            .saturating_add(policy.len() as u64)
            .saturating_add(4096);
        let mut current = self.lake_bytes.load(Ordering::Acquire);
        loop {
            let next = current
                .checked_add(bytes)
                .filter(|total| *total <= LAKE_PIN_LIMIT)
                .ok_or_else(invalid)?;
            match self.lake_bytes.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }
        let reservation = PinReservation {
            counter: self.lake_bytes.clone(),
            bytes,
        };
        let reader = catalog.verified_archive(&source, domain, limits).await?;
        let snapshot = self
            .catalog()
            .read_manifest(&source.branch, Some(source.head))
            .await?;
        if reader.publication().source != source
            || snapshot.branch != source.branch
            || snapshot.commit != source.head
            || snapshot.schema != source.schema
            || snapshot.lake.as_ref() != Some(&reader.publication().snapshots)
            || reader.files().len() > limits.max_objects
        {
            return Err(Error::Fenced);
        }
        let mut total = 0u64;
        for file in reader.files() {
            total = total
                .checked_add(file.length)
                .filter(|v| *v <= limits.max_bytes)
                .ok_or_else(invalid)?;
        }
        let pin = PinnedLakeArchive {
            host: self.clone(),
            ctx: ctx.clone(),
            domain,
            policy: Bytes::copy_from_slice(&policy),
            generation,
            issued,
            reader,
            expires,
            _reservation: reservation,
        };
        pin.check(ctx).await?;
        Ok(pin)
    }
}
/// Host-owned pinned, verified directory. Reading its chunks still needs a fresh authorization.
pub struct LakeFiles {
    reader: Arc<dyn LakeReader>,
    domain: [u8; 32],
    limits: BundleLimits,
}
impl LakeFiles {
    pub fn publication(&self) -> &LakePublication {
        self.reader.publication()
    }
    pub fn files(&self) -> &[LakeFile] {
        self.reader.files()
    }
}
impl OntoBase {
    async fn authorize_lake_now(&self, ctx: &AuthContext) -> Result<(BranchVersion, [u8; 32])> {
        let (source, domain, _) = self.lake_identity(ctx).await?;
        let current = self.catalog().branch_version(&source.branch).await?;
        if current.generation != source.generation {
            return Err(Error::Fenced);
        }
        if source.head != current.head {
            let mut now = ctx.clone();
            now.snapshot.commit = current.head;
            if self.lake_identity(&now).await?.1 != domain {
                return Err(Error::PermissionDenied);
            }
        }
        Ok((source, domain))
    }
    pub async fn open_lake_files(
        &self,
        ctx: &AuthContext,
        layout: LakeLayout,
        limits: BundleLimits,
    ) -> Result<LakeFiles> {
        let (source, domain) = self.authorize_lake_now(ctx).await?;
        let reader = self
            .catalog()
            .open_lake_files(&source, domain, layout, limits)
            .await?;
        if reader.publication().source != source || reader.files().len() > limits.max_objects {
            return Err(Error::PermissionDenied);
        }
        let mut total = 0u64;
        let mut names = BTreeSet::new();
        for f in reader.files() {
            total = total
                .checked_add(f.length)
                .filter(|v| *v <= limits.max_bytes)
                .ok_or_else(|| Error::InvalidInput {
                    field: "lake files",
                    reason: "file set exceeds budget".into(),
                })?;
            if !names.insert(&f.name) {
                return Err(Error::InvalidInput {
                    field: "lake files",
                    reason: "duplicate file name".into(),
                });
            }
        }
        Ok(LakeFiles {
            reader,
            domain,
            limits,
        })
    }
    pub async fn read_lake_chunk(
        &self,
        ctx: &AuthContext,
        pin: &LakeFiles,
        id: [u8; 32],
        offset: u64,
        n: u32,
    ) -> Result<Bytes> {
        let (source, domain) = self.authorize_lake_now(ctx).await?;
        if source != pin.publication().source || domain != pin.domain {
            return Err(Error::PermissionDenied);
        }
        let Some(file) = pin.files().iter().find(|f| f.digest == id) else {
            return Err(Error::PermissionDenied);
        };
        if n == 0
            || n > pin.limits.max_chunk_bytes
            || offset
                .checked_add(n.into())
                .is_none_or(|end| end > file.length)
        {
            return Err(Error::InvalidInput {
                field: "lake chunk",
                reason: "invalid range".into(),
            });
        }
        let bytes = pin.reader.read(id, offset, n).await?;
        if bytes.len() != n as usize {
            return Err(Error::InvalidInput {
                field: "lake chunk",
                reason: "incomplete read".into(),
            });
        }
        Ok(bytes)
    }
}
