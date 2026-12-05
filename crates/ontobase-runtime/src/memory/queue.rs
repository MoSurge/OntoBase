//! Host-driven queue for closed session and window consolidation. Each poll
//! admits at most one transaction through the normal fenced memory publisher.
use std::{collections::VecDeque, mem::size_of};

use super::{Consolidation, MemoryTier, invalid};
use crate::OntoBase;
use ontobase_traits::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConsolidationTrigger {
    SessionEnd,
    WindowClosed,
}

pub struct ConsolidationAttempt {
    pub id: u64,
    pub trigger: ConsolidationTrigger,
    pub attempt: u8,
    pub retry_queued: bool,
    pub result: Result<ActionReceipt>,
}

struct Entry {
    id: u64,
    trigger: ConsolidationTrigger,
    attempt: u8,
    bytes: usize,
    ctx: AuthContext,
    job: Consolidation,
    control: ActionControl,
}

/// The host owns the queue and drives it on its executor. Dropping a poll
/// leaves its job queued. If the source commit won the race, the same command
/// key recovers its durable receipt on the next poll.
pub struct ConsolidationQueue {
    jobs: VecDeque<Entry>,
    max_jobs: usize,
    max_bytes: usize,
    max_retries: u8,
    bytes: usize,
    next_id: u64,
}

impl ConsolidationQueue {
    pub fn new(max_jobs: usize, max_payload_bytes: usize, max_retries: u8) -> Result<Self> {
        if !(1..=65_536).contains(&max_jobs)
            || !(1..=256 * 1024 * 1024).contains(&max_payload_bytes)
            || max_retries > 8
        {
            return Err(invalid(
                "consolidation queue",
                "invalid admission or retry budget",
            ));
        }
        Ok(Self {
            jobs: VecDeque::new(),
            max_jobs,
            max_bytes: max_payload_bytes,
            max_retries,
            bytes: 0,
            next_id: 0,
        })
    }

    pub fn enqueue(
        &mut self,
        trigger: ConsolidationTrigger,
        ctx: &AuthContext,
        job: &Consolidation,
        control: ActionControl,
    ) -> Result<u64> {
        control.check()?;
        let snapshot = ctx.snapshot.commit;
        if job.source_epoch != snapshot {
            return Err(Error::Conflict {
                expected: job.source_epoch,
                actual: snapshot,
            });
        }
        if self.jobs.len() >= self.max_jobs {
            return Err(Error::ReasoningBudget {
                epoch: snapshot,
                stratum: None,
                rule: None,
                resource: "consolidation queue jobs",
                used: self.jobs.len() + 1,
                limit: self.max_jobs,
            });
        }
        let bytes = charge(ctx, job, self.max_bytes.saturating_sub(self.bytes))?;
        let id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| invalid("consolidation job id", "exhausted"))?;
        let mut owned = job.clone();
        // A small Bytes::slice may retain backing storage of unbounded size.
        owned.document = Bytes::copy_from_slice(&job.document);
        self.jobs.push_back(Entry {
            id,
            trigger,
            attempt: 1,
            bytes,
            ctx: ctx.clone(),
            job: owned,
            control,
        });
        self.next_id = id;
        self.bytes += bytes;
        Ok(id)
    }

    pub fn pending(&self) -> usize {
        self.jobs.len()
    }
    pub fn payload_bytes(&self) -> usize {
        self.bytes
    }

    pub fn cancel(&mut self, id: u64) -> bool {
        let Some(i) = self.jobs.iter().position(|j| j.id == id) else {
            return false;
        };
        if let Some(entry) = self.jobs.remove(i) {
            entry.control.cancel();
            self.bytes -= entry.bytes;
            return true;
        }
        false
    }

    pub async fn run_next(&mut self, db: &OntoBase) -> Option<ConsolidationAttempt> {
        let entry = self.jobs.front()?;
        let result = match entry.control.check() {
            Ok(()) => {
                db.consolidate_memory(&entry.ctx, &entry.job, entry.control.clone())
                    .await
            }
            Err(error) => Err(error),
        };
        self.finish(result)
    }

    fn finish(&mut self, result: Result<ActionReceipt>) -> Option<ConsolidationAttempt> {
        let mut entry = self.jobs.pop_front()?;
        // A stale source snapshot requires a newly authorized job. Backend
        // failures and durable-commit notification failures retain their key.
        let retry_queued = entry.attempt <= self.max_retries
            && entry.control.check().is_ok()
            && matches!(
                &result,
                Err(Error::Backend { .. } | Error::SourceCommitted { .. })
            );
        let report = ConsolidationAttempt {
            id: entry.id,
            trigger: entry.trigger,
            attempt: entry.attempt,
            retry_queued,
            result,
        };
        if retry_queued {
            entry.attempt += 1;
            self.jobs.push_back(entry);
        } else {
            self.bytes -= entry.bytes;
        }
        Some(report)
    }
}

fn charge(ctx: &AuthContext, job: &Consolidation, remaining: usize) -> Result<usize> {
    let mut bytes = size_of::<Entry>();
    let mut add = |n: usize| {
        bytes = bytes.saturating_add(n);
        if bytes > remaining {
            Err(Error::ReasoningBudget {
                epoch: job.source_epoch,
                stratum: None,
                rule: None,
                resource: "consolidation queue bytes",
                used: bytes,
                limit: remaining,
            })
        } else {
            Ok(())
        }
    };
    for n in [
        job.document.len(),
        job.key.len(),
        ctx.principal.len(),
        ctx.namespace.len(),
        ctx.snapshot.branch.name.len(),
    ] {
        add(n)?;
    }
    if let MemoryTier::Procedural { catalog_object, .. } = &job.tier {
        add(catalog_object.len())?;
    }
    add(job
        .origins
        .len()
        .saturating_mul(size_of::<ExtractionSupport>()))?;
    for proof in &job.origins {
        add(proof.evidence.len().saturating_mul(size_of::<FactId>()))?;
    }
    for tag in ctx.policy_tags.iter().chain(job.policy_tags.iter()) {
        add(size_of::<std::sync::Arc<str>>().saturating_add(tag.len()))?;
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ontobase_id::EntityId;
    use std::time::Duration;

    fn input() -> (AuthContext, Consolidation, ActionControl) {
        let ctx = AuthContext {
            snapshot: SnapshotView {
                branch: BranchName {
                    tenant: TenantId(1),
                    name: "main".into(),
                },
                commit: CommitEpoch(8),
                valid_at: Some(TimestampNs(2)),
            },
            principal: "operator".into(),
            namespace: "public".into(),
            policy_tags: Default::default(),
        };
        let job = Consolidation {
            generation: 1,
            schema: SchemaEpoch(1),
            source_epoch: CommitEpoch(8),
            key: "session".into(),
            version: 1,
            tier: MemoryTier::Semantic,
            subject: NodeId::Entity(EntityId::new(1, 1).unwrap()),
            class: ConceptId::new(1, 2).unwrap(),
            predicate: PredId::new(5),
            document: Bytes::from_static(b"{}"),
            valid: ValidInterval::ALL,
            policy_tags: Default::default(),
            origins: vec![],
        };
        (ctx, job, ActionControl::new(Duration::from_secs(5)))
    }
    fn failure() -> Result<ActionReceipt> {
        Err(Error::Backend {
            operation: "notify",
            source: Box::new(std::io::Error::other("transient")),
        })
    }
    #[test]
    fn admission_cancellation_and_stale_snapshots_release_capacity() {
        let (ctx, mut job, control) = input();
        let mut q = ConsolidationQueue::new(1, 8192, 2).unwrap();
        let id = q
            .enqueue(
                ConsolidationTrigger::SessionEnd,
                &ctx,
                &job,
                control.clone(),
            )
            .unwrap();
        assert!(matches!(
            q.enqueue(
                ConsolidationTrigger::WindowClosed,
                &ctx,
                &job,
                control.clone()
            ),
            Err(Error::ReasoningBudget {
                resource: "consolidation queue jobs",
                ..
            })
        ));
        assert!(q.cancel(id));
        assert!(control.check().is_err());
        assert_eq!(q.payload_bytes(), 0);
        let (_, _, control) = input();
        job.source_epoch = CommitEpoch(7);
        assert!(matches!(
            q.enqueue(
                ConsolidationTrigger::SessionEnd,
                &ctx,
                &job,
                control.clone()
            ),
            Err(Error::Conflict { .. })
        ));
        job.source_epoch = ctx.snapshot.commit;
        job.document = vec![0; 8192].into();
        assert!(matches!(
            q.enqueue(ConsolidationTrigger::SessionEnd, &ctx, &job, control),
            Err(Error::ReasoningBudget {
                resource: "consolidation queue bytes",
                ..
            })
        ));
        assert_eq!(q.pending(), 0);
    }
    #[test]
    fn recoverable_retry_moves_behind_fresh_jobs_and_is_bounded() {
        let (ctx, job, control) = input();
        let mut q = ConsolidationQueue::new(2, 8192, 1).unwrap();
        let first = q
            .enqueue(
                ConsolidationTrigger::SessionEnd,
                &ctx,
                &job,
                control.clone(),
            )
            .unwrap();
        let second = q
            .enqueue(ConsolidationTrigger::WindowClosed, &ctx, &job, control)
            .unwrap();
        let attempt = q.finish(failure()).unwrap();
        assert!(attempt.retry_queued);
        assert_eq!(attempt.id, first);
        let stale = q
            .finish(Err(Error::Conflict {
                expected: CommitEpoch(8),
                actual: CommitEpoch(9),
            }))
            .unwrap();
        assert!(!stale.retry_queued);
        assert_eq!(stale.id, second);
        let last = q.finish(failure()).unwrap();
        assert_eq!(
            (last.id, last.attempt, last.retry_queued),
            (first, 2, false)
        );
        assert_eq!((q.pending(), q.payload_bytes()), (0, 0));
    }
}
