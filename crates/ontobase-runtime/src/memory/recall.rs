use super::*;
use crate::ActionContext;
use ontobase_segment::{graph::GraphBudget, search::SnapshotSearch};
use std::collections::BTreeSet;

const GRAPH: GraphBudget = GraphBudget {
    max_nodes: 16384,
    max_edges: 65536,
    max_segments: 8,
};
const HEAT_LIMIT: usize = 4096;

#[derive(Clone, Copy)]
pub struct MemoryRanking {
    pub version: u64,
    pub decay: DecayPolicy,
    pub cold_below: f64,
}
#[derive(Clone, Debug)]
pub struct RankedMemory {
    pub fact: FactRecord,
    pub tier: MemoryTier,
    pub proofs: Vec<ExtractionSupport>,
    pub weight: f64,
    pub policy_version: u64,
    pub cold_candidate: bool,
}
fn heat_key(ctx: &AuthContext, id: FactId, domain: &[u8]) -> Bytes {
    let mut d = Digest(blake3::Hasher::new_derive_key("OntoBase access domain v1"));
    d.add(ctx.principal.as_bytes());
    d.add(ctx.namespace.as_bytes());
    d.tags(&ctx.policy_tags);
    d.add(domain);
    d.add(&id.to_be_bytes());
    Bytes::from([b"memory/heat/v1/".as_slice(), &d.finish()].concat())
}
fn instant(ctx: &AuthContext) -> Result<TimestampNs> {
    ctx.snapshot
        .valid_at
        .ok_or_else(|| invalid("memory recall", "a fixed business instant is required"))
}
fn visible_access(value: &[u8], ctx: &AuthContext, created: TimestampNs) -> Result<TimestampNs> {
    let at = instant(ctx)?;
    if !value.len().is_multiple_of(16) || value.len() > 16 * HEAT_LIMIT {
        return Err(invalid("access metadata", "invalid observation history"));
    }
    let mut last = created;
    for pair in value.as_chunks::<16>().0 {
        let [floor, t] = pair.as_chunks::<8>().0 else {
            return Err(invalid("access metadata", "invalid observation pair"));
        };
        let t = TimestampNs(i64::from_be_bytes(*t));
        if u64::from_be_bytes(*floor) < ctx.snapshot.commit.0 && t <= at {
            last = last.max(t);
        }
    }
    Ok(last)
}
impl OntoBase {
    async fn heat_domain(&self, ctx: &AuthContext) -> Result<Option<Bytes>> {
        let domain = self.security().memory_access_domain(ctx).await?;
        if domain
            .as_ref()
            .is_some_and(|d| d.is_empty() || d.len() > 4096)
        {
            return Err(invalid(
                "memory access domain",
                "expected 1–4096 bytes from security evaluator",
            ));
        }
        Ok(domain)
    }
    pub(super) async fn memory_evidence(
        &self,
        ctx: &AuthContext,
        ids: &BTreeSet<FactId>,
    ) -> Result<Vec<FactRecord>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let at = instant(ctx)?;
        let mut rows = self
            .storage()
            .decision_facts(&ctx.snapshot, &ids.iter().copied().collect::<Vec<_>>())
            .await?;
        if rows.len() > GRAPH.max_edges {
            return Err(invalid("memory evidence", "row budget exceeded"));
        }
        rows.retain(|r| {
            r.handle.kind == FactKind::Stated && ids.contains(&r.handle.id) && r.valid.contains(at)
        });
        let handles = rows.iter().map(|r| r.handle.clone()).collect::<Vec<_>>();
        let mask = self.security().filter_facts(ctx, &handles).await?;
        if mask.max().is_some_and(|i| i as usize >= handles.len()) {
            return Err(Error::PermissionDenied);
        }
        Ok(rows
            .into_iter()
            .enumerate()
            .filter(|(i, _)| mask.contains(*i as u32))
            .map(|(_, r)| r)
            .collect())
    }
    async fn visible_memory_sources(
        &self,
        ctx: &AuthContext,
        proofs: &[ExtractionSupport],
    ) -> Result<Vec<ExtractionSupport>> {
        if proofs.is_empty() {
            return Ok(vec![]);
        }
        let proofs = normalize(proofs)?;
        let ids = proofs
            .iter()
            .flat_map(|p| p.evidence.iter().copied())
            .collect();
        let media = SnapshotSearch::open_with_analyzers(
            self.storage(),
            self.catalog(),
            self.security(),
            ctx,
            GRAPH,
            self.text_analyzers().clone(),
        )
        .await?;
        let bodies = crate::extraction::source_spans(
            self.storage(),
            self.security(),
            ctx,
            &media,
            &proofs.iter().map(|p| p.source).collect(),
        )
        .await?;
        let mut guards = self
            .memory_evidence(ctx, &ids)
            .await?
            .into_iter()
            .map(|r| r.handle.id)
            .collect::<BTreeSet<_>>();
        guards.extend(
            media
                .decision_witnesses(&ids)
                .into_iter()
                .map(|r| r.handle.id),
        );
        Ok(proofs
            .into_iter()
            .filter(|p| {
                bodies.get(&p.source).is_some_and(|ws| !ws.is_empty())
                    && p.evidence.iter().all(|w| guards.contains(w))
            })
            .collect())
    }
    pub(crate) async fn require_memory_sources(
        &self,
        ctx: &AuthContext,
        proofs: &[ExtractionSupport],
    ) -> Result<()> {
        if self.visible_memory_sources(ctx, proofs).await?.len() != normalize(proofs)?.len() {
            return Err(Error::PermissionDenied);
        }
        Ok(())
    }
    /// Rank explicit candidates from retrieval. Both their own handles and every
    /// conjunct of each proof must survive the requested snapshot before scoring.
    pub async fn recall_memory(
        &self,
        ctx: &AuthContext,
        ids: &[FactId],
        policy: MemoryRanking,
    ) -> Result<Vec<RankedMemory>> {
        let at = instant(ctx)?;
        if ids.len() > LIMIT || policy.version == 0 || !(0.0..=1.).contains(&policy.cold_below) {
            return Err(invalid("memory recall", "invalid budget or policy"));
        }
        let pinned = self
            .catalog()
            .read_manifest(&ctx.snapshot.branch, Some(ctx.snapshot.commit))
            .await?;
        if pinned.commit != ctx.snapshot.commit {
            return Err(Error::Fenced);
        }
        let version = self.catalog().branch_version(&ctx.snapshot.branch).await?;
        let model = self.memory_model(ctx, pinned.schema).await?;
        let rows = self
            .memory_evidence(ctx, &ids.iter().copied().collect())
            .await?;
        let selected: Vec<_> = rows.iter().map(|r| r.handle.id).collect();
        let sources = self
            .storage()
            .extraction_supports(&ctx.snapshot, &selected)
            .await?;
        let descriptors = self
            .storage()
            .memory_descriptors(&ctx.snapshot, &selected)
            .await?;
        if sources.len() != rows.len() || descriptors.len() != rows.len() {
            return Err(Error::PermissionDenied);
        }
        let mut candidates = vec![];
        let mut requested = vec![];
        for ((r, origins), meta) in rows.into_iter().zip(sources).zip(descriptors) {
            let managed = model
                .definition()
                .functional_at_time
                .contains(&r.predicate.get());
            let tier = match meta {
                Some(bytes) => MemoryTier::decode_descriptor(&bytes)?,
                None if managed => MemoryTier::Semantic,
                None => continue,
            };
            let direct = managed && origins.is_empty();
            let roots = normalize(&origins)?;
            if requested.len() + roots.len() + 1 > LIMIT {
                return Err(invalid(
                    "memory recall",
                    "aggregate evidence budget exceeded",
                ));
            }
            requested.extend_from_slice(&roots);
            let episode =
                matches!(tier, MemoryTier::Episodic { .. }).then_some(ExtractionSupport {
                    source: ExtractionSource {
                        passage: r.subject,
                        body: r.handle.id,
                    },
                    evidence: vec![],
                });
            requested.extend(episode.iter().cloned());
            candidates.push((r, tier, roots, episode, direct));
        }
        let eligible: BTreeSet<_> = self
            .visible_memory_sources(ctx, &requested)
            .await?
            .into_iter()
            .collect();
        let domain = self.heat_domain(ctx).await?;
        let mut out = vec![];
        for (r, tier, origins, episode, direct) in candidates {
            if episode.is_some_and(|p| !eligible.contains(&p)) {
                continue;
            }
            let proofs: Vec<_> = origins
                .into_iter()
                .filter(|p| eligible.contains(p))
                .collect();
            if matches!(tier, MemoryTier::Semantic | MemoryTier::Procedural { .. })
                && proofs.is_empty()
                && !direct
            {
                continue;
            }
            let heat = match &domain {
                Some(domain) => {
                    self.storage()
                        .memory_checkpoint(&version, &heat_key(ctx, r.handle.id, domain))
                        .await?
                }
                None => None,
            };
            let last = visible_access(
                heat.as_ref().map_or(&[], |c| c.value.as_ref()),
                ctx,
                r.valid.start(),
            )?;
            let count = proofs
                .iter()
                .map(|p| p.source)
                .collect::<BTreeSet<_>>()
                .len();
            let immortal = model.definition().immortal.contains(&r.predicate.get());
            let weight = policy.decay.weight(at, last, count, immortal);
            out.push(RankedMemory {
                fact: r,
                tier,
                proofs,
                weight,
                policy_version: policy.version,
                cold_candidate: !immortal && weight < policy.cold_below,
            });
        }
        out.sort_by(|a, b| {
            b.weight
                .total_cmp(&a.weight)
                .then(a.fact.handle.id.cmp(&b.fact.handle.id))
        });
        Ok(out)
    }
    /// Record explicit access in a private metadata transaction. Head fencing
    /// gives the first subsequent branch commit a precise, immutable boundary.
    pub async fn record_memory_access(
        &self,
        ctx: &AuthContext,
        id: FactId,
        key: &str,
        control: ActionControl,
    ) -> Result<ActionReceipt> {
        let at = instant(ctx)?;
        let version = self.catalog().branch_version(&ctx.snapshot.branch).await?;
        let mut current = ctx.clone();
        current.snapshot.commit = version.head;
        let domain = self
            .heat_domain(&current)
            .await?
            .ok_or(Error::Unsupported {
                operation: "security-scoped memory access metadata",
            })?;
        let rows = self
            .memory_evidence(&current, &[id].into_iter().collect())
            .await?;
        let descriptors = self
            .storage()
            .memory_descriptors(&current.snapshot, &[id])
            .await?;
        let ([row], [descriptor]) = (rows.as_slice(), descriptors.as_slice()) else {
            return Err(Error::PermissionDenied);
        };
        let tier = match descriptor {
            Some(bytes) => MemoryTier::decode_descriptor(bytes)?,
            None if self
                .memory_model(&current, version.schema)
                .await?
                .definition()
                .functional_at_time
                .contains(&row.predicate.get()) =>
            {
                MemoryTier::Semantic
            }
            None => return Err(Error::PermissionDenied),
        };
        if matches!(tier, MemoryTier::Episodic { .. }) {
            self.require_memory_sources(
                &current,
                &[ExtractionSupport {
                    source: ExtractionSource {
                        passage: row.subject,
                        body: id,
                    },
                    evidence: vec![],
                }],
            )
            .await?;
        }
        let op = "_sys_memory_access_v1";
        let mut d = Digest::new(ctx, version.generation, version.schema, op, key)?;
        let k = heat_key(ctx, id, &domain);
        d.add(&k);
        d.add(&at.0.to_be_bytes());
        let txn = Command {
            version,
            key: receipt_key(ctx, op, key),
            hash: d.finish(),
            control,
        };
        if let Some(r) = self.replay_memory(&current, &txn).await? {
            return Ok(r);
        }
        let prior = self.storage().memory_checkpoint(&txn.version, &k).await?;
        let old = prior.as_ref().map_or(&[][..], |c| c.value.as_ref());
        visible_access(old, ctx, at)?;
        if old.len() >= HEAT_LIMIT * 16 {
            return Err(invalid("access metadata", "observation budget exceeded"));
        }
        let expected = prior.as_ref().map(|c| c.revision);
        let revision = expected
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| invalid("access revision", "overflow"))?;
        let checkpoint = MemoryCheckpointUpdate {
            key: k,
            expected,
            revision,
            value: Bytes::from(
                [old, &txn.version.head.0.to_be_bytes(), &at.0.to_be_bytes()].concat(),
            ),
        };
        self.publish_memory(
            ctx,
            txn,
            Payload {
                checkpoint: Some(checkpoint),
                advance_epoch: true,
                ..Default::default()
            },
        )
        .await
    }
}
impl ActionContext<'_> {
    /// Keep evidence from a recalled program or passage in the same host-owned
    /// decision transcript used by query, PPR and the Wasm action gate.
    pub async fn recall_memory(
        &mut self,
        ids: &[FactId],
        policy: MemoryRanking,
    ) -> Result<Vec<RankedMemory>> {
        let rows = self
            .memory_host()
            .recall_memory(self.context(), ids, policy)
            .await?;
        for r in &rows {
            self.include_evidence(r.fact.handle.trust);
            self.bind_evidence(&r.fact.handle.id.to_be_bytes());
            for p in &r.proofs {
                self.bind_evidence(&p.source.body.to_be_bytes());
                for id in &p.evidence {
                    self.bind_evidence(&id.to_be_bytes());
                }
            }
        }
        Ok(rows)
    }
}
