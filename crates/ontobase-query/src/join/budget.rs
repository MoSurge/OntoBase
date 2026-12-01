use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use datafusion_execution::memory_pool::{MemoryConsumer, MemoryPool, MemoryReservation};
use ontobase_traits::{Error, Result};

#[derive(Debug, Clone)]
pub struct JoinOptions {
    pub max_visits: usize,
    pub max_probes: usize,
    pub max_rows: usize,
    pub max_bytes: usize,
    pub batch_rows: usize,
    pub timeout: Duration,
    /// Set to false for a control with identical semantics and fixed probe order.
    pub degree_aware: bool,
}

impl Default for JoinOptions {
    fn default() -> Self {
        Self {
            max_visits: 1_000_000,
            max_probes: 250_000,
            max_rows: 100_000,
            max_bytes: 64 << 20,
            batch_rows: 256,
            timeout: Duration::from_secs(10),
            degree_aware: true,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("graph join reached its {resource} limit ({limit})")]
pub struct JoinBudgetExceeded {
    pub resource: &'static str,
    pub limit: usize,
}

fn exhausted(resource: &'static str, limit: usize) -> Error {
    Error::Backend {
        operation: "FreeJoinExec",
        source: Box::new(JoinBudgetExceeded { resource, limit }),
    }
}

fn charge(count: &AtomicUsize, n: usize, max: usize, resource: &'static str) -> Result<()> {
    let mut old = count.load(Ordering::Relaxed);
    loop {
        let next = old
            .checked_add(n)
            .filter(|next| *next <= max)
            .ok_or_else(|| exhausted(resource, max))?;
        match count.compare_exchange_weak(old, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Ok(()),
            Err(actual) => old = actual,
        }
    }
}

struct Counters {
    options: JoinOptions,
    deadline: Instant,
    physical: AtomicUsize,
    probes: AtomicUsize,
    bytes: AtomicUsize,
    pool: MemoryReservation,
}

#[derive(Clone)]
pub struct JoinContext(Arc<Counters>);

impl JoinContext {
    pub(super) fn new(
        options: JoinOptions,
        pool: &Arc<dyn MemoryPool>,
    ) -> datafusion_common::Result<Self> {
        let deadline = Instant::now().checked_add(options.timeout).ok_or_else(|| {
            datafusion_common::DataFusionError::Plan("join deadline overflow".into())
        })?;
        Ok(Self(Arc::new(Counters {
            options,
            deadline,
            physical: 0.into(),
            probes: 0.into(),
            bytes: 0.into(),
            pool: MemoryConsumer::new("FreeJoinExec").register(pool),
        })))
    }
    pub(super) fn options(&self) -> &JoinOptions {
        &self.0.options
    }
    pub(super) fn deadline(&self) -> Instant {
        self.0.deadline
    }
    pub(super) fn timeout_error(&self) -> Error {
        Error::Timeout {
            operation: "FreeJoinExec",
            timeout: self.options().timeout,
        }
    }
    pub fn check(&self) -> Result<()> {
        if Instant::now() >= self.deadline() {
            Err(self.timeout_error())
        } else {
            Ok(())
        }
    }
    pub fn visit(&self, n: usize) -> Result<()> {
        self.check()?;
        charge(
            &self.0.physical,
            n,
            self.options().max_visits,
            "physical visits",
        )?;
        Ok(())
    }
    pub fn remaining_visits(&self) -> usize {
        self.options().max_visits - self.0.physical.load(Ordering::Relaxed)
    }
    pub fn remaining_time(&self) -> Duration {
        self.deadline().saturating_duration_since(Instant::now())
    }
    pub fn remaining_bytes(&self) -> usize {
        self.options().max_bytes - self.0.bytes.load(Ordering::Relaxed)
    }
    pub fn reserve(&self, bytes: usize) -> Result<JoinReservation> {
        let mut reservation = JoinReservation {
            context: self.clone(),
            pool: self.0.pool.new_empty(),
        };
        reservation.grow(bytes)?;
        Ok(reservation)
    }
    pub(super) fn probe(&self) -> Result<()> {
        self.check()?;
        charge(&self.0.probes, 1, self.options().max_probes, "index probes")
    }
}

/// Held while a buffer is live. Dropping releases the request and DataFusion pool reservations.
pub struct JoinReservation {
    context: JoinContext,
    pool: MemoryReservation,
}
impl JoinReservation {
    pub fn grow(&mut self, bytes: usize) -> Result<()> {
        let ctx = &self.context;
        charge(&ctx.0.bytes, bytes, ctx.options().max_bytes, "memory bytes")?;
        if let Err(error) = self.pool.try_grow(bytes) {
            ctx.0.bytes.fetch_sub(bytes, Ordering::Relaxed);
            return Err(Error::Backend {
                operation: "FreeJoinExec memory pool",
                source: Box::new(error),
            });
        }
        Ok(())
    }
}
impl Drop for JoinReservation {
    fn drop(&mut self) {
        self.context
            .0
            .bytes
            .fetch_sub(self.pool.size(), Ordering::Relaxed);
    }
}

pub(super) fn budget_error(
    resource: &'static str,
    max: usize,
) -> datafusion_common::DataFusionError {
    df_error(exhausted(resource, max))
}
pub(super) fn df_error(error: Error) -> datafusion_common::DataFusionError {
    datafusion_common::DataFusionError::External(Box::new(error))
}
