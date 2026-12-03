//! Durable, backend-independent action effects and replay contracts.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crate::{BranchName, Bytes, CommitEpoch, Error, Result, WriteBatch};

/// Public correlation data. Possession grants no authority to execute an action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalTicket {
    pub id: Arc<str>,
    pub snapshot: crate::SnapshotView,
    pub schema: crate::SchemaEpoch,
    pub branch_identity: u64,
    pub impact: ApprovalImpact,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ApprovalImpact {
    NotSimulated,
    Simulated {
        additions: u64,
        withdrawals: u64,
        conflicts_added: u64,
        conflicts_removed: u64,
    },
}

/// Kept exclusively by the trusted approval adapter at host composition.
/// An authority created elsewhere cannot attest to this runtime's decisions.
#[derive(Default, Clone)]
pub struct ApprovalAuthority(Arc<()>);

/// Process-local attestation. Deliberately has no wire representation.
pub struct TrustedApproval {
    issuer: ApprovalAuthority,
    ticket_id: Arc<str>,
    approver: crate::AuthContext,
}

impl TrustedApproval {
    pub fn ticket_id(&self) -> &str {
        &self.ticket_id
    }
}

impl ApprovalAuthority {
    /// The host adapter supplies the authenticated approval officer.
    pub fn attest(&self, ticket_id: Arc<str>, approver: crate::AuthContext) -> TrustedApproval {
        TrustedApproval {
            issuer: self.clone(),
            ticket_id,
            approver,
        }
    }

    pub fn verify<'a>(&self, decision: &'a TrustedApproval) -> Result<&'a crate::AuthContext> {
        if Arc::ptr_eq(&self.0, &decision.issuer.0) {
            Ok(&decision.approver)
        } else {
            Err(Error::PermissionDenied)
        }
    }
}

/// Keys are private to a principal and namespace on one tenant-qualified branch.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ActionReceiptKey {
    pub branch: BranchName,
    pub principal: Arc<str>,
    pub namespace: Arc<str>,
    pub action: Arc<str>,
    pub key: Arc<str>,
}

/// Original result returned on every successful retry, including after restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionReceipt {
    pub commit: CommitEpoch,
    pub output: Bytes,
}

/// Request-wide deadline shared by the guest, host validation and storage.
#[derive(Debug, Clone)]
pub struct ActionControl {
    start: Instant,
    timeout: Duration,
    cancelled: Arc<AtomicBool>,
}

impl ActionControl {
    pub fn new(timeout: Duration) -> Self {
        Self {
            start: Instant::now(),
            timeout,
            cancelled: Arc::default(),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Intersect this request's deadline with a host ceiling; clones share
    /// the original start time and cancellation signal.
    pub fn bounded(&self, limit: Duration) -> Self {
        Self {
            timeout: self.timeout.min(limit),
            ..self.clone()
        }
    }

    pub fn remaining(&self) -> Duration {
        self.timeout.saturating_sub(self.start.elapsed())
    }

    /// Storage must check under its commit lock immediately before admitting
    /// the durable batch. Once admitted, return the outcome of that batch.
    pub fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(Error::Cancelled {
                operation: "action",
            });
        }
        if self.remaining().is_zero() {
            return Err(Error::Timeout {
                operation: "action",
                timeout: self.timeout,
            });
        }
        Ok(())
    }
}

/// Prepared by an authorized action host. request_hash binds the canonical
/// caller parameters and execution contract, independent of the retry's head.
#[derive(Debug, Clone)]
pub struct ActionCommit {
    pub key: ActionReceiptKey,
    pub request_hash: [u8; 32],
    pub expected_head: CommitEpoch,
    pub writes: WriteBatch,
    pub output: Bytes,
    pub control: ActionControl,
}
