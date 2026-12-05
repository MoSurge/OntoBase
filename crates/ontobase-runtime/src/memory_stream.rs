//! Host-owned stream jobs. A job receives a dedicated, access-partitioned raw input.
use crate::{OntoBase, memory::SlotCommand};
use ontobase_memory::stream::Window;
pub use ontobase_memory::stream::{BridgeConfig, RawArchive, Sample, Transition};
use ontobase_traits::*;
use std::sync::Arc;

/// Trusted configuration. Each authoritative slot has one producer; the source
/// adapter verifies the source and its labels before accepting a sample.
#[derive(Clone)]
pub struct StreamBinding {
    pub source: Arc<str>,
    pub unit: Arc<str>,
    pub version: u64,
    pub slot: MemorySlot,
    pub on: EncodedValue,
    pub namespace: Arc<str>,
    pub policy_tags: Arc<PolicyTagSet>,
    pub trust: TrustTier,
    /// One immutable source partition may be anchored to a Passage version and
    /// conjunctive decision evidence. All of these premises protect the state.
    pub origin: Option<ExtractionSupport>,
}

impl StreamBinding {
    fn partition(
        &self,
        v: &BranchVersion,
        ctx: &AuthContext,
        config: BridgeConfig,
    ) -> Result<blake3::Hash> {
        if self.source.is_empty()
            || self.unit.is_empty()
            || self.source.len() > 1024
            || self.unit.len() > 128
        {
            return Err(Error::InvalidInput {
                field: "source partition",
                reason: "invalid source identifier or unit".into(),
            });
        }
        if self
            .origin
            .as_ref()
            .is_some_and(|p| p.evidence.len() > 256 || self.trust != TrustTier::ExternalUntrusted)
        {
            return Err(Error::InvalidInput {
                field: "source partition",
                reason: "invalid source proof budget or trust".into(),
            });
        }
        let mut h = blake3::Hasher::new_derive_key("OntoBase/stream-partition/v1");
        let mut field = |value: &[u8]| {
            h.update(&(value.len() as u64).to_be_bytes());
            h.update(value);
        };
        field(&v.branch.tenant.0.to_be_bytes());
        field(v.branch.name.as_bytes());
        field(&v.generation.to_be_bytes());
        field(&v.schema.0.to_be_bytes());
        field(self.source.as_bytes());
        field(self.unit.as_bytes());
        field(&self.version.to_be_bytes());
        field(&self.slot.subject.to_be_bytes());
        field(&self.slot.predicate.to_be_bytes());
        field(self.on.as_bytes());
        field(self.namespace.as_bytes());
        field(ctx.principal.as_bytes());
        field(&(ctx.policy_tags.len() as u64).to_be_bytes());
        for tag in &ctx.policy_tags {
            field(tag.as_bytes());
        }
        field(&[match self.trust {
            TrustTier::SystemVerified => 0,
            TrustTier::UserDirect => 1,
            TrustTier::ExternalUntrusted => 2,
        }]);
        field(&(self.policy_tags.len() as u64).to_be_bytes());
        for tag in self.policy_tags.iter() {
            field(tag.as_bytes());
        }
        field(&[u8::from(self.origin.is_some())]);
        if let Some(origin) = &self.origin {
            field(&origin.source.passage.to_be_bytes());
            field(&origin.source.body.to_be_bytes());
            field(&(origin.evidence.len() as u64).to_be_bytes());
            for id in &origin.evidence {
                field(&id.to_be_bytes());
            }
        }
        for n in [
            config.low,
            config.high,
            config.window_ns,
            config.enter_ns,
            config.recover_ns,
            config.sample_period_ns,
            config.max_sample_gap,
        ] {
            field(&n.to_be_bytes());
        }
        field(&config.max_window_samples.to_be_bytes());
        Ok(h.finalize())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SampleOutcome {
    /// Raw input is durable. Only the last confirmed sequence can be committed upstream.
    Buffered,
    Checkpoint,
    /// Payload exactly matches the immutable raw source. Consult confirmed_sequence
    /// for the local publication boundary when the duplicate was buffered.
    Duplicate,
    Published(Transition, ActionReceipt),
}

pub struct MemoryStream {
    db: OntoBase,
    ctx: AuthContext,
    version: BranchVersion,
    binding: StreamBinding,
    key: Bytes,
    command_prefix: String,
    raw_digest: [u8; 32],
    active_since: Option<TimestampNs>,
    config: BridgeConfig,
    archive: Arc<dyn RawArchive>,
    window: Window,
    revision: Option<u64>,
}

impl MemoryStream {
    pub async fn open(
        db: OntoBase,
        ctx: AuthContext,
        binding: StreamBinding,
        config: BridgeConfig,
        archive: Arc<dyn RawArchive>,
        control: &ActionControl,
    ) -> Result<Self> {
        control.check()?;
        config.validate()?;
        if binding.namespace != ctx.namespace || !binding.policy_tags.is_subset(&ctx.policy_tags) {
            return Err(Error::PermissionDenied);
        }
        let version = db.catalog().branch_version(&ctx.snapshot.branch).await?;
        let mut ctx = ctx;
        ctx.snapshot.commit = version.head;
        db.security()
            .authorize_memory_slot(&ctx, binding.slot)
            .await?;
        if let Some(origin) = &binding.origin {
            db.require_memory_sources(&ctx, std::slice::from_ref(origin))
                .await?;
        }
        let partition = binding.partition(&version, &ctx, config)?;
        let key = Bytes::copy_from_slice(partition.as_bytes());
        let checkpoint = db.storage().memory_checkpoint(&version, &key).await?;
        let (window, raw_digest, active_since) = match &checkpoint {
            Some(cp) => {
                let (cursor, digest) = cp.value.split_at_checked(43).ok_or(Error::Fenced)?;
                let (digest, since) = digest.split_first_chunk::<32>().ok_or(Error::Fenced)?;
                let since = i64::from_be_bytes(since.try_into().map_err(|_| Error::Fenced)?);
                let restored =
                    Window::restore(config, archive.as_ref(), &key, cp.revision, cursor, control)
                        .await?;
                // An earlier source commit can be durable even if the worker died before notifying L2.
                db.reasoner()
                    .submit_committed(&version.branch, version.head)
                    .await?;
                let active_since = restored.active().then_some(TimestampNs(since));
                (restored, *digest, active_since)
            }
            None => (Window::new(config)?, *partition.as_bytes(), None),
        };
        Ok(Self {
            db,
            ctx,
            version,
            binding,
            key,
            command_prefix: format!("stream/{}/", partition.to_hex()),
            raw_digest,
            active_since,
            config,
            archive,
            window,
            revision: checkpoint.map(|c| c.revision),
        })
    }

    /// Highest source offset safe to acknowledge upstream. Uncheckpointed input is replayable.
    pub fn confirmed_sequence(&self) -> Option<u64> {
        self.revision
    }
    pub fn processed_sequence(&self) -> Option<u64> {
        self.window.last_seq()
    }

    async fn authorized(&self, at: Option<TimestampNs>) -> Result<(BranchVersion, AuthContext)> {
        let version = self
            .db
            .catalog()
            .branch_version(&self.version.branch)
            .await?;
        if version.generation != self.version.generation || version.schema != self.version.schema {
            return Err(Error::Fenced);
        }
        let mut ctx = self.ctx.clone();
        ctx.snapshot.commit = version.head;
        ctx.snapshot.valid_at = at;
        self.db
            .security()
            .authorize_memory_slot(&ctx, self.binding.slot)
            .await?;
        if let Some(origin) = &self.binding.origin {
            self.db
                .require_memory_sources(&ctx, std::slice::from_ref(origin))
                .await?;
        }
        Ok((version, ctx))
    }

    pub async fn process(
        &mut self,
        sample: Sample,
        control: &ActionControl,
    ) -> Result<SampleOutcome> {
        control.check()?;
        let (version, ctx) = self.authorized(Some(sample.at)).await?;
        if self
            .window
            .last_seq()
            .is_some_and(|last| sample.seq <= last)
        {
            // Source verifies the original payload even for old, already published offsets.
            self.archive.acknowledge(&self.key, sample, control).await?;
            return Ok(SampleOutcome::Duplicate);
        }
        let pending = self.window.preview(sample)?;
        self.archive.acknowledge(&self.key, sample, control).await?;
        control.check()?;
        // The durable cursor authenticates the full source prefix, including the
        // windows that established dwell before the current rolling window.
        let mut digest = blake3::Hasher::new_keyed(&self.raw_digest);
        digest.update(&sample.seq.to_be_bytes());
        digest.update(&sample.at.0.to_be_bytes());
        digest.update(&sample.value.to_be_bytes());
        digest.update(&[u8::from(sample.restart_window)]);
        let raw_digest = *digest.finalize().as_bytes();
        let active_since = match pending.transition {
            Some(Transition::Enter) => Some(sample.at),
            Some(Transition::Recover) => None,
            None => self.active_since,
        };
        let distance = self
            .revision
            .map_or_else(|| sample.seq.saturating_add(1), |old| sample.seq - old);
        let outcome = if pending.transition.is_some()
            || distance >= u64::from(self.config.checkpoint_every)
        {
            let mut cursor = pending.checkpoint();
            cursor.extend(raw_digest);
            cursor.extend(active_since.map_or(0, |t| t.0).to_be_bytes());
            let cp = MemoryCheckpointUpdate {
                key: self.key.clone(),
                expected: self.revision,
                revision: sample.seq,
                value: cursor.into(),
            };
            let outcome = if let Some(transition) = pending.transition {
                // For a managed slot, strictly positive non-overlapping intervals make
                // (slot, valid_start, value) an immutable activation identity. Read it
                // at the very head passed to the fenced commit. A previous winner with
                // this exact cursor can replay its receipt after a lost response.
                let stored = self
                    .db
                    .storage()
                    .memory_checkpoint(&version, &self.key)
                    .await?;
                if !stored
                    .as_ref()
                    .is_some_and(|s| s.revision == cp.revision && s.value == cp.value)
                {
                    let mut history = ctx.snapshot.clone();
                    history.valid_at = None;
                    let latest = self
                        .db
                        .storage()
                        .memory_slot(&history, self.binding.slot)
                        .await?;
                    let open = latest.as_ref().filter(|r| r.valid.end().is_none());
                    let matches = match (transition, open) {
                        (Transition::Enter, None) => true,
                        (Transition::Recover, Some(row)) => {
                            self.active_since == Some(row.valid.start())
                                && row.object == self.binding.on
                        }
                        _ => false,
                    };
                    if !matches {
                        return Err(Error::MemoryTimelineConflict);
                    }
                }
                let command = SlotCommand {
                    generation: version.generation,
                    schema: version.schema,
                    key: format!("{}{}", self.command_prefix, sample.seq).into(),
                    slot: self.binding.slot,
                    at: sample.at,
                    value: (transition == Transition::Enter).then_some(self.binding.on),
                    trust: self.binding.trust,
                    policy_tags: self.binding.policy_tags.clone(),
                    origins: if transition == Transition::Enter {
                        self.binding.origin.iter().cloned().collect()
                    } else {
                        vec![]
                    },
                };
                let receipt = self
                    .db
                    .transition_memory_checkpoint(&ctx, &command, Some(cp), control.clone())
                    .await?;
                SampleOutcome::Published(transition, receipt)
            } else {
                let lease = self
                    .db
                    .storage()
                    .acquire_write_lease(&version, control.remaining())
                    .await?;
                control.check()?;
                self.db
                    .storage()
                    .checkpoint_memory(&version, &lease, cp)
                    .await?;
                SampleOutcome::Checkpoint
            };
            self.revision = Some(sample.seq);
            outcome
        } else {
            SampleOutcome::Buffered
        };
        pending.accept();
        self.raw_digest = raw_digest;
        self.active_since = active_since;
        Ok(outcome)
    }

    /// Replay at most one bounded page of raw-acknowledged samples past the durable cursor.
    /// Repeat until zero. A lost reply is safe to retry with the same immutable source.
    pub async fn replay(&mut self, limit: usize, control: &ActionControl) -> Result<usize> {
        control.check()?;
        if !(1..=4096).contains(&limit) {
            return Err(Error::InvalidInput {
                field: "stream replay",
                reason: "page limit outside 1..=4096".into(),
            });
        }
        // Check current authority before reading even a single item of the partition.
        self.authorized(self.ctx.snapshot.valid_at).await?;
        let first = match self.window.last_seq() {
            Some(u64::MAX) => return Ok(0),
            Some(last) => last + 1,
            None => 0,
        };
        let page = self.archive.read(&self.key, first, limit, control).await?;
        if page.len() > limit {
            return Err(Error::InvalidInput {
                field: "stream replay",
                reason: "oversized archive page".into(),
            });
        }
        let n = page.len();
        for (i, sample) in page.into_iter().enumerate() {
            if Some(sample.seq) != first.checked_add(i as u64) {
                return Err(Error::IdempotencyConflict);
            }
            self.process(sample, control).await?;
        }
        Ok(n)
    }
}
