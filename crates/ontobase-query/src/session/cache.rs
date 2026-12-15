//! Host opt-in. Entries are never looked up by a hash alone. A partition
//! has its own fixed counter, retained even across unregister and re-bind.
use super::*;
use std::{
    any::{Any, TypeId},
    collections::VecDeque,
    ops::Deref,
    sync::{
        Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};
const CAP: usize = 32 << 20;
const SLOTS: usize = 8;
type Payload = Arc<dyn Any + Send + Sync>;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheMode {
    Closure,
    Projection,
}

#[derive(Default)]
struct Partition {
    current: Mutex<Option<Arc<Registration>>>,
    used: Arc<AtomicUsize>,
}
#[derive(Default)]
struct Inner {
    partitions: [Partition; SLOTS],
    owner: Mutex<Option<Owners>>,
}
struct Owners {
    storage: std::sync::Weak<dyn StorageBackend>,
    catalog: std::sync::Weak<dyn CatalogControlPlane>,
    reasoner: std::sync::Weak<dyn ReasoningScheduler>,
    security: std::sync::Weak<dyn SecurityEvaluator>,
}
#[derive(Clone, Default)]
pub struct ViewCache(Arc<Inner>);
struct Registration {
    scope: AuthContext,
    fingerprint: std::sync::OnceLock<Box<[u8]>>,
    clock: Arc<AtomicU64>,
    generation: u64,
    enabled: std::sync::atomic::AtomicBool,
    mode: CacheMode,
    entries: Mutex<VecDeque<(Key, TypeId, Payload)>>,
    serial: Arc<tokio::sync::Mutex<()>>,
    hits: AtomicU64,
    fills: AtomicU64,
}
impl Registration {
    fn valid(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
            && self.clock.load(Ordering::Acquire) == self.generation
    }
    fn matches(&self, ctx: &AuthContext) -> bool {
        self.valid()
            && self.scope.principal == ctx.principal
            && self.scope.namespace == ctx.namespace
            && self.scope.policy_tags == ctx.policy_tags
            && self.scope.snapshot.branch == ctx.snapshot.branch
    }
    // Even a changed plugin scope for the same principal and visible tags
    // must never be able to evict the previous domain's snapshots.
    fn binds(&self, domain: &[u8]) -> bool {
        trusted_domain(Some(domain))
            && self.fingerprint.get_or_init(|| Box::from(domain)).as_ref() == domain
    }
    fn revoke(&self) {
        self.enabled.store(false, Ordering::Release);
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}
fn denied() -> Error {
    Error::PermissionDenied
}
impl ViewCache {
    /// Register a single domain. The clock is controlled by the trusted host,
    /// never by a query client. Rotate before changing policy and re-register
    /// only after installing the replacement evaluator.
    pub fn register(
        &self,
        slot: usize,
        ctx: &AuthContext,
        mode: CacheMode,
        clock: Arc<AtomicU64>,
    ) -> Result<()> {
        let part = self.0.partitions.get(slot).ok_or_else(denied)?;
        if scope_len(ctx) > 60000 {
            return Err(denied());
        }
        let mut guard = part.current.lock().map_err(|_| denied())?;
        if let Some(old) = guard.as_ref() {
            old.revoke()
        }
        *guard = Some(Arc::new(Registration {
            scope: ctx.clone(),
            fingerprint: Default::default(),
            generation: clock.load(Ordering::Acquire),
            clock,
            mode,
            enabled: true.into(),
            entries: Mutex::default(),
            serial: Arc::new(tokio::sync::Mutex::new(())),
            hits: 0.into(),
            fills: 0.into(),
        }));
        Ok(())
    }
    pub fn unregister(&self, slot: usize) {
        if let Some(p) = self.0.partitions.get(slot)
            && let Some(old) = p.current.lock().unwrap_or_else(|e| e.into_inner()).take()
        {
            old.revoke()
        }
    }
    pub fn stats(&self, slot: usize) -> (u64, u64) {
        self.0
            .partitions
            .get(slot)
            .and_then(|p| {
                p.current.lock().ok()?.as_ref().map(|s| {
                    (
                        s.hits.load(Ordering::Relaxed),
                        s.fills.load(Ordering::Relaxed),
                    )
                })
            })
            .unwrap_or_default()
    }
}
fn scope_len(ctx: &AuthContext) -> usize {
    ctx.policy_tags.iter().fold(
        ctx.principal.len() + ctx.namespace.len() + ctx.snapshot.branch.name.len(),
        |v, t| v.saturating_add(128 + t.len()),
    )
}

#[derive(Clone, PartialEq, Eq)]
struct Key {
    domain_digest: [u8; 32],
    raw: Vec<u8>,
    snapshot: SnapshotView,
    generation: u64,
    schema: SchemaEpoch,
    rules: [u8; 32],
    view: GovernanceView,
    // Only replay a successful transcript for the *identical* logical envelope.
    // Any smaller or larger allowance executes the ordinary cold checks.
    budget: [usize; 4],
    timeout: std::time::Duration,
    context: [usize; 6],
}
fn trusted_domain(d: Option<&[u8]>) -> bool {
    d.is_some_and(|x| !x.is_empty() && x.len() <= 65536)
}
fn identity(ctx: &AuthContext, domain: &[u8], version: u64) -> Vec<u8> {
    let mut buf = b"OntoBase/authorized-domain/1".to_vec();
    buf.extend(ctx.snapshot.branch.tenant.0.to_be_bytes());
    buf.extend(version.to_be_bytes());
    for field in [
        ctx.snapshot.branch.name.as_bytes(),
        ctx.principal.as_bytes(),
        ctx.namespace.as_bytes(),
        domain,
    ]
    .into_iter()
    .chain(ctx.policy_tags.iter().map(|s| s.as_bytes()))
    {
        buf.extend((field.len() as u64).to_be_bytes());
        buf.extend(field);
    }
    buf
}

struct Reservation {
    counter: Arc<AtomicUsize>,
    bytes: usize,
}
impl Drop for Reservation {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}
/// The charge survives LRU eviction until the last in-flight reader exits.
pub struct Cached<T> {
    value: T,
    _charge: Reservation,
    generation: std::sync::Weak<Registration>,
}
impl<T> Cached<T> {
    pub fn check(&self) -> Result<()> {
        if self.generation.upgrade().is_some_and(|g| g.valid()) {
            Ok(())
        } else {
            Err(denied())
        }
    }
}
impl<T> Deref for Cached<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

pub struct CacheTicket {
    reg: Arc<Registration>,
    counter: Arc<AtomicUsize>,
    key: Key,
    _lock: tokio::sync::OwnedMutexGuard<()>,
}
impl CacheTicket {
    pub fn mode(&self) -> CacheMode {
        self.reg.mode
    }
    pub fn check(&self) -> Result<()> {
        if self.reg.valid() {
            Ok(())
        } else {
            Err(denied())
        }
    }
    pub fn lookup<T: Any + Send + Sync>(&self) -> Result<Option<Arc<Cached<T>>>> {
        let mut q = self.reg.entries.lock().map_err(|_| denied())?;
        self.check()?;
        let Some(i) = q
            .iter()
            .position(|(k, t, _)| *k == self.key && *t == TypeId::of::<T>())
        else {
            return Ok(None);
        };
        let item = q.remove(i).ok_or_else(denied)?;
        let arc = item
            .2
            .clone()
            .downcast::<Cached<T>>()
            .map_err(|_| denied())?;
        q.push_back(item);
        self.reg.hits.fetch_add(1, Ordering::Relaxed);
        Ok(Some(arc))
    }
    /// The value is ready for handoff. Over-quota admission bypasses caching.
    pub fn retain<T: Any + Send + Sync>(
        &self,
        value: T,
        charge: usize,
    ) -> Result<Option<Arc<Cached<T>>>> {
        let bytes =
            charge.saturating_add(2048 + self.key.raw.len() + self.key.snapshot.branch.name.len());
        self.check()?;
        if bytes > CAP - 131072 {
            return Ok(None);
        }
        let mut q = self.reg.entries.lock().map_err(|_| denied())?;
        self.check()?;
        while q.len() >= 4
            || self.counter.load(Ordering::Acquire).saturating_add(bytes) > CAP - 131072
        {
            // Removing a pinned entry would not recover its charge.
            let Some(i) = q.iter().position(|(_, _, p)| Arc::strong_count(p) == 1) else {
                return Ok(None);
            };
            q.remove(i);
        }
        self.counter.fetch_add(bytes, Ordering::AcqRel);
        let arc = Arc::new(Cached {
            value,
            generation: Arc::downgrade(&self.reg),
            _charge: Reservation {
                counter: self.counter.clone(),
                bytes,
            },
        });
        q.push_back((self.key.clone(), TypeId::of::<T>(), arc.clone()));
        self.reg.fills.fetch_add(1, Ordering::Relaxed);
        Ok(Some(arc))
    }
}

impl QueryEngine {
    /// A cache shared across factories must be bound to the same plugin set.
    pub fn with_view_cache(mut self, cache: ViewCache) -> Self {
        let sec = self.protected_security.as_ref().unwrap_or(&self.security);
        let attached = Owners {
            storage: Arc::downgrade(&self.storage),
            catalog: Arc::downgrade(&self.catalog),
            reasoner: Arc::downgrade(&self.reasoner),
            security: Arc::downgrade(sec),
        };
        let mut g = cache.0.owner.lock().unwrap_or_else(|e| e.into_inner());
        let o = g.get_or_insert_with(|| Owners {
            storage: attached.storage.clone(),
            catalog: attached.catalog.clone(),
            reasoner: attached.reasoner.clone(),
            security: attached.security.clone(),
        });
        if o.storage.ptr_eq(&attached.storage)
            && o.security.ptr_eq(&attached.security)
            && o.catalog.ptr_eq(&attached.catalog)
            && o.reasoner.ptr_eq(&attached.reasoner)
        {
            self.views = Some(cache.clone());
        }
        self
    }

    /// Only trusted internal adapters with private payload types can consume
    /// the corresponding entries. This method grants no access to a graph.
    pub async fn cache_ticket(
        &self,
        ctx: &AuthContext,
        view: GovernanceView,
        budget: ReasoningBudget,
        context: [usize; 6],
    ) -> Result<Option<CacheTicket>> {
        let Some(cache) = &self.views else {
            return Ok(None);
        };
        let Some((part, reg)) = cache.0.partitions.iter().find_map(|p| {
            let r = p.current.lock().ok()?.as_ref()?.clone();
            r.matches(ctx).then_some((p, r))
        }) else {
            return Ok(None);
        };
        // Serialize construction only within this host-issued partition.
        // A cancelled waiter drops its queue position. No data lock crosses await.
        let lock = reg.serial.clone().lock_owned().await;
        if !reg.valid() {
            return Err(denied());
        }
        let sec = self.protected_security.as_ref().unwrap_or(&self.security);
        let Some(domain) = sec.memory_access_domain(ctx).await? else {
            return Ok(None);
        };
        sec.authorize_rdf_scope(ctx).await?;
        if !reg.binds(&domain) {
            return Ok(None);
        }
        self.storage
            .protected_evidence_v1()?
            .check_snapshot(&ctx.snapshot)
            .await?;
        let s = &ctx.snapshot;
        if s.valid_at.is_none() {
            sec.historical_grants(ctx, &[]).await?.into_rows(0)?;
        }
        let version = match self.catalog.branch_version(&s.branch).await {
            Ok(v) if v.branch == s.branch && v.head >= s.commit => v,
            Err(Error::Unsupported { .. }) => return Ok(None),
            Err(e) => return Err(e),
            _ => return Err(denied()),
        };
        let m = self
            .catalog
            .read_manifest(&s.branch, Some(s.commit))
            .await?;
        let Some(cp) = self
            .storage
            .entailed_checkpoint(&s.branch, Some(s.commit))
            .await?
        else {
            return Ok(None);
        };
        if cp.epoch != s.commit
            || cp.schema != m.schema
            || m.commit != s.commit
            || m.branch != s.branch
            || m.segment_checkpoint > s.commit
            || m.segments.len() > 8
        {
            return Ok(None);
        }
        let raw = identity(ctx, &domain, reg.generation);
        let key = Key {
            domain_digest: *blake3::hash(&raw).as_bytes(),
            raw,
            snapshot: s.clone(),
            generation: version.generation,
            schema: m.schema,
            rules: cp.rules,
            view,
            budget: [
                budget.max_candidates,
                budget.max_derived,
                budget.max_depth,
                budget.max_bytes,
            ],
            timeout: budget.timeout,
            context,
        };
        let ticket = CacheTicket {
            reg,
            counter: part.used.clone(),
            key,
            _lock: lock,
        };
        ticket.check()?;
        Ok(Some(ticket))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    fn ctx() -> AuthContext {
        AuthContext {
            snapshot: SnapshotView {
                branch: BranchName {
                    tenant: TenantId(5),
                    name: "branch".into(),
                },
                commit: CommitEpoch(9),
                valid_at: Some(TimestampNs(10)),
            },
            principal: "reader".into(),
            namespace: "public".into(),
            policy_tags: Default::default(),
        }
    }
    fn ticket(c: &ViewCache) -> CacheTicket {
        let p = &c.0.partitions[0];
        let reg = p.current.lock().unwrap().clone().unwrap();
        let key = Key {
            domain_digest: [0; 32],
            raw: identity(&ctx(), b"tenant", 0),
            snapshot: ctx().snapshot,
            generation: 1,
            schema: SchemaEpoch(3),
            rules: [1; 32],
            view: GovernanceView::AuthorizedDomain,
            budget: [1024; 4],
            timeout: Duration::from_secs(10),
            context: [0; 6],
        };
        CacheTicket {
            counter: p.used.clone(),
            key,
            _lock: reg.serial.clone().try_lock_owned().unwrap(),
            reg,
        }
    }
    fn fixture() -> (ViewCache, Arc<AtomicU64>) {
        let c = ViewCache::default();
        let clock = Arc::new(AtomicU64::new(0));
        c.register(0, &ctx(), CacheMode::Projection, clock.clone())
            .unwrap();
        (c, clock)
    }
    #[test]
    fn scope_collision_hidden_epoch_branch_and_policy_isolation() {
        let (c, clock) = fixture();
        let mut t = ticket(&c);
        let v = t.retain(12u16, 100).unwrap().unwrap();
        assert!(!t.reg.binds(b""));
        assert!(t.reg.binds(b"group1"));
        assert!(!t.reg.binds(b"group2"));
        let mut role = ctx();
        role.policy_tags.insert("other".into());
        let mut tenant = ctx();
        tenant.snapshot.branch.tenant = TenantId(6);
        for different in [role, tenant] {
            assert!(!t.reg.matches(&different));
            t.key.raw = identity(&different, b"tenant", 0); // force same digest
            assert!(t.lookup::<u16>().unwrap().is_none());
        }
        t.key.raw = identity(&ctx(), b"tenant", 0);
        assert!(t.lookup::<u16>().unwrap().is_some());
        for i in 0..6 {
            let old = t.key.clone();
            match i {
                0 => t.key.generation += 1,
                1 => t.key.snapshot.commit.0 += 1,
                2 => t.key.snapshot.valid_at = None,
                3 => t.key.budget[2] -= 1,
                4 => t.key.schema.0 += 1,
                _ => t.key.rules[1] += 1,
            }
            assert!(t.lookup::<u16>().unwrap().is_none());
            t.key = old;
        }
        clock.fetch_add(1, Ordering::Release);
        assert!(v.check().is_err() && t.lookup::<u16>().is_err() && t.retain(2u16, 100).is_err());
    }
    #[test]
    fn cancellation_overquota_and_active_pins_do_not_lend_bytes() {
        let (c, _) = fixture();
        let t = ticket(&c);
        assert!(t.retain(1u8, CAP).unwrap().is_none());
        assert!(t.retain(1u8, usize::MAX).unwrap().is_none());
        let mut waiting = Box::pin(t.reg.serial.clone().lock_owned());
        assert!(futures_util::FutureExt::now_or_never(waiting.as_mut()).is_none());
        drop(waiting);
        drop(t); // cancelled before installing any entry
        assert_eq!(c.stats(0), (0, 0));
        let t = ticket(&c);
        let borrowed = t.retain(3u8, CAP / 2).unwrap().unwrap();
        assert!(t.retain(4u8, CAP / 2).unwrap().is_none());
        c.unregister(0);
        assert!(borrowed.check().is_err());
        assert!(t.counter.load(Ordering::Acquire) >= CAP / 2);
        drop(borrowed);
        assert_eq!(t.counter.load(Ordering::Acquire), 0);
        for empty in [None, Some(&[][..]), Some(&[0u8; 65537][..])] {
            assert!(!trusted_domain(empty));
        }
    }
    #[test]
    fn four_entries_lru_per_partition() {
        let (c, _) = fixture();
        let mut t = ticket(&c);
        for e in [1, 2, 3, 4, 1, 5] {
            t.key.snapshot.commit = CommitEpoch(e);
            if t.lookup::<u64>().unwrap().is_none() {
                t.retain(e, 123).unwrap();
            }
        }
        t.key.snapshot.commit = CommitEpoch(2);
        assert!(t.lookup::<u64>().unwrap().is_none());
        t.key.snapshot.commit = CommitEpoch(1);
        assert!(t.lookup::<u64>().unwrap().is_some());
        assert_eq!(c.stats(0), (2, 5));
        assert!(
            c.register(8, &ctx(), CacheMode::Closure, Arc::new(AtomicU64::new(1)))
                .is_err()
        );
    }
}
