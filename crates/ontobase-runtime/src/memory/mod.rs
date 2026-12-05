//! Snapshot- and schema-bound host operations over the six injected plugins.
use crate::OntoBase;
use ontobase_traits::*;
use std::{collections::BTreeMap, sync::Arc, time::Duration};

pub use ontobase_memory::{ranking::DecayPolicy, timeline::SlotCommand};
mod observations;
mod queue;
pub use observations::{ObservationConflict, ObservationWitness};
mod recall;
mod tiers;
pub use queue::*;
pub use recall::*;
pub use tiers::*;

const LIMIT: usize = 1024;
fn invalid(field: &'static str, text: impl ToString) -> Error {
    Error::InvalidInput {
        field,
        reason: text.to_string(),
    }
}
struct Digest(blake3::Hasher);
impl Digest {
    fn new(
        ctx: &AuthContext,
        generation: u64,
        schema: SchemaEpoch,
        op: &str,
        key: &str,
    ) -> Result<Self> {
        if key.is_empty() || key.len() > LIMIT {
            return Err(invalid("memory command key", "invalid length"));
        }
        let mut d = Self(blake3::Hasher::new_derive_key(
            "OntoBase memory transaction v1",
        ));
        for part in [
            op.as_bytes(),
            key.as_bytes(),
            &generation.to_be_bytes(),
            &schema.0.to_be_bytes(),
            &ctx.snapshot.branch.tenant.0.to_be_bytes(),
            ctx.snapshot.branch.name.as_bytes(),
            ctx.namespace.as_bytes(),
            ctx.principal.as_bytes(),
        ] {
            d.add(part);
        }
        Ok(d)
    }
    fn add(&mut self, bytes: &[u8]) {
        self.0.update(&(bytes.len() as u64).to_be_bytes());
        self.0.update(bytes);
    }
    fn tags(&mut self, tags: &PolicyTagSet) {
        self.add(&(tags.len() as u64).to_be_bytes());
        for tag in tags {
            self.add(tag.as_bytes());
        }
    }
    fn origins(&mut self, proofs: &[ExtractionSupport]) {
        self.add(&(proofs.len() as u64).to_be_bytes());
        for p in proofs {
            self.add(&p.source.passage.to_be_bytes());
            self.add(&p.source.body.to_be_bytes());
            self.add(&(p.evidence.len() as u64).to_be_bytes());
            for id in &p.evidence {
                self.add(&id.to_be_bytes());
            }
        }
    }
    fn finish(&self) -> [u8; 32] {
        *self.0.finalize().as_bytes()
    }
}
fn fact_id(ctx: &AuthContext, hash: &[u8; 32], role: &[u8]) -> Result<FactId> {
    let mut word = [0; 8];
    word[3..].copy_from_slice(&blake3::keyed_hash(hash, role).as_bytes()[..5]);
    FactId::new(ctx.snapshot.branch.tenant.0, u64::from_be_bytes(word))
        .map_err(|e| invalid("memory fact id", e))
}
fn receipt_key(ctx: &AuthContext, op: &str, key: &str) -> ActionReceiptKey {
    ActionReceiptKey {
        branch: ctx.snapshot.branch.clone(),
        principal: ctx.principal.clone(),
        namespace: ctx.namespace.clone(),
        action: op.into(),
        key: key.into(),
    }
}
fn spec(op: &str) -> ActionSpec {
    ActionSpec {
        name: op.into(),
        risk: ActionRisk::AutoCommit,
    }
}
fn normalize(proofs: &[ExtractionSupport]) -> Result<Vec<ExtractionSupport>> {
    if proofs.len() > LIMIT
        || proofs
            .iter()
            .map(|p| p.evidence.len())
            .try_fold(0usize, usize::checked_add)
            .is_none_or(|n| n > LIMIT)
    {
        return Err(invalid("memory sources", "proof budget exceeded"));
    }
    let mut proofs = proofs.to_vec();
    for p in &mut proofs {
        p.evidence.sort();
        p.evidence.dedup();
    }
    proofs.sort();
    proofs.dedup();
    Ok(proofs)
}
struct Command {
    version: BranchVersion,
    key: ActionReceiptKey,
    hash: [u8; 32],
    control: ActionControl,
}
#[derive(Default)]
struct Payload {
    writes: WriteBatch,
    media: MediaBatch,
    prior: Vec<FactRecord>,
    slot: Option<MemorySlot>,
    origins: BTreeMap<FactId, Vec<ExtractionSupport>>,
    checkpoint: Option<MemoryCheckpointUpdate>,
    texts: BTreeMap<u64, String>,
    advance_epoch: bool,
    output: Bytes,
}
impl OntoBase {
    async fn memory_version(
        &self,
        ctx: &AuthContext,
        generation: u64,
        schema: SchemaEpoch,
    ) -> Result<BranchVersion> {
        let v = self.catalog().branch_version(&ctx.snapshot.branch).await?;
        if v.generation != generation || v.schema != schema {
            return Err(Error::Fenced);
        }
        Ok(v)
    }
    async fn replay_memory(
        &self,
        ctx: &AuthContext,
        cmd: &Command,
    ) -> Result<Option<ActionReceipt>> {
        cmd.control.check()?;
        if let Some(r) = self
            .storage()
            .lookup_memory_receipt(&cmd.key, cmd.hash)
            .await?
        {
            self.security()
                .authorize_receipt_read(ctx, &cmd.key)
                .await?;
            return self.memory_entail(ctx, r, &cmd.control).await.map(Some);
        }
        Ok(None)
    }
    async fn memory_entail(
        &self,
        ctx: &AuthContext,
        receipt: ActionReceipt,
        control: &ActionControl,
    ) -> Result<ActionReceipt> {
        let outcome = async {
            control.check()?;
            self.reasoner()
                .submit_committed(&ctx.snapshot.branch, receipt.commit)
                .await?;
            self.reasoner()
                .wait_entailed(receipt.commit, control.remaining())
                .await?;
            Ok(())
        }
        .await;
        outcome.map_err(|source| Error::SourceCommitted {
            epoch: receipt.commit,
            source: Box::new(source),
        })?;
        Ok(receipt)
    }
    async fn publish_memory(
        &self,
        ctx: &AuthContext,
        cmd: Command,
        p: Payload,
    ) -> Result<ActionReceipt> {
        cmd.control.check()?;
        if cmd.version.head != ctx.snapshot.commit {
            return Err(Error::Conflict {
                expected: ctx.snapshot.commit,
                actual: cmd.version.head,
            });
        }
        let mut effects = p.writes.changes.clone();
        effects.extend(p.media.fields.iter().map(|f| FactChange {
            kind: if f.value.is_some() {
                ChangeKind::Insert
            } else {
                ChangeKind::Retract
            },
            fact: f.fact.clone(),
        }));
        // Slot authority was checked on the address before reading a prior row.
        // Conditioning that privilege on read access to the occupant would
        // distinguish an empty slot from a hidden-only slot.
        if p.slot.is_none() {
            self.security()
                .authorize_action_effects(ctx, &spec(&cmd.key.action), &p.prior, &effects)
                .await?;
        }
        let lease = self
            .storage()
            .acquire_write_lease(&cmd.version, cmd.control.remaining())
            .await?;
        let r = self
            .storage()
            .commit_memory(MemoryCommit {
                lease,
                schema: cmd.version.schema,
                slot: p.slot,
                media: p.media,
                origins: p.origins,
                checkpoint: p.checkpoint,
                advance_epoch: p.advance_epoch,
                texts: p.texts,
                action: ActionCommit {
                    key: cmd.key,
                    expected_head: cmd.version.head,
                    request_hash: cmd.hash,
                    writes: p.writes,
                    output: p.output,
                    control: cmd.control.clone(),
                },
            })
            .await
            .map_err(|e| match e {
                Error::ConstraintViolations { .. } => {
                    Error::ConstraintViolations { violations: vec![] }
                }
                other => other,
            })?;
        self.memory_entail(ctx, r, &cmd.control).await
    }

    pub async fn transition_memory(
        &self,
        ctx: &AuthContext,
        cmd: &SlotCommand,
        control: ActionControl,
    ) -> Result<ActionReceipt> {
        self.transition_memory_checkpoint(ctx, cmd, None, control)
            .await
    }
    /// Only a host-bound bridge may attach its durable offset/window to an authority write.
    pub(crate) async fn transition_memory_checkpoint(
        &self,
        ctx: &AuthContext,
        cmd: &SlotCommand,
        checkpoint: Option<MemoryCheckpointUpdate>,
        control: ActionControl,
    ) -> Result<ActionReceipt> {
        let control = control.bounded(Duration::from_secs(30));
        control.check()?;
        let version = self.memory_version(ctx, cmd.generation, cmd.schema).await?;
        let mut current = ctx.clone();
        current.snapshot.commit = version.head;
        current.snapshot.valid_at = Some(cmd.at);
        self.security()
            .authorize_memory_slot(&current, cmd.slot)
            .await?;
        if !cmd.policy_tags.is_subset(&current.policy_tags) {
            return Err(Error::PermissionDenied);
        }
        let origins = normalize(&cmd.origins)?;
        if !origins.is_empty() && (cmd.value.is_none() || cmd.trust != TrustTier::ExternalUntrusted)
        {
            return Err(invalid(
                "memory source",
                "sourced values must retain external taint",
            ));
        }
        let op = "_sys_memory_slot_v1";
        let mut d = Digest::new(ctx, cmd.generation, cmd.schema, op, &cmd.key)?;
        d.add(&cmd.slot.subject.to_be_bytes());
        d.add(&cmd.slot.predicate.to_be_bytes());
        d.add(&cmd.at.0.to_be_bytes());
        d.add(cmd.value.as_ref().map_or(&[], |v| v.as_bytes()));
        d.add(&[match cmd.trust {
            TrustTier::SystemVerified => 1,
            TrustTier::UserDirect => 2,
            TrustTier::ExternalUntrusted => 3,
        }]);
        d.tags(&cmd.policy_tags);
        d.origins(&origins);
        if let Some(update) = &checkpoint {
            d.add(&update.key);
            d.add(
                update
                    .expected
                    .map(u64::to_be_bytes)
                    .as_slice()
                    .as_flattened(),
            );
            d.add(&update.revision.to_be_bytes());
            d.add(&update.value);
        }
        let hash = d.finish();
        let txn = Command {
            version,
            key: receipt_key(ctx, op, &cmd.key),
            hash,
            control,
        };
        if !origins.is_empty() {
            current.snapshot.valid_at = Some(cmd.at);
            self.require_memory_sources(&current, &origins).await?;
        }
        if let Some(r) = self.replay_memory(&current, &txn).await? {
            return Ok(r);
        }
        if txn.version.head != ctx.snapshot.commit {
            return Err(Error::Conflict {
                expected: ctx.snapshot.commit,
                actual: txn.version.head,
            });
        }
        let mut history = ctx.snapshot.clone();
        history.valid_at = None;
        let latest = self.storage().memory_slot(&history, cmd.slot).await?;
        let plan = ontobase_memory::timeline::plan(
            cmd,
            ctx,
            latest.as_ref(),
            fact_id(ctx, &hash, b"activate")?,
        )?;
        if let Some(id) = plan.active
            && plan.writes.changes.is_empty()
        {
            let original = self.storage().extraction_supports(&history, &[id]).await?;
            let [supports] = original.as_slice() else {
                return Err(Error::PermissionDenied);
            };
            if origins.is_empty() != supports.is_empty() {
                return Err(Error::MemoryTimelineConflict);
            }
        }
        let proofs = plan
            .active
            .filter(|_| !origins.is_empty())
            .map(|id| (id, origins))
            .into_iter()
            .collect();
        let output = plan
            .active
            .map(|id| Bytes::copy_from_slice(&id.to_be_bytes()))
            .unwrap_or_default();
        self.publish_memory(
            ctx,
            txn,
            Payload {
                slot: Some(cmd.slot),
                prior: latest.into_iter().collect(),
                writes: plan.writes,
                origins: proofs,
                output,
                checkpoint,
                ..Default::default()
            },
        )
        .await
    }
}
