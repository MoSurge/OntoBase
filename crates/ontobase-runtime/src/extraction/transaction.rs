use super::*;

pub(super) fn receipt_key(ctx: &AuthContext, action: &str, key: &str) -> ActionReceiptKey {
    ActionReceiptKey {
        branch: ctx.snapshot.branch.clone(),
        principal: ctx.principal.clone(),
        namespace: ctx.namespace.clone(),
        action: action.into(),
        key: key.into(),
    }
}
pub(super) async fn authorize(
    host: &OntoBase,
    ctx: &AuthContext,
    key: &ActionReceiptKey,
    prior: &[FactRecord],
    changes: &[FactChange],
) -> Result<()> {
    host.security()
        .authorize_action_effects(
            ctx,
            &ActionSpec {
                name: key.action.clone(),
                risk: ActionRisk::AutoCommit,
            },
            prior,
            changes,
        )
        .await
}
fn frame(h: &mut blake3::Hasher, bytes: &[u8]) {
    h.update(&(bytes.len() as u64).to_be_bytes());
    h.update(bytes);
}
pub(super) fn request_digest(ctx: &AuthContext, epoch: u64, req: &ExtractionRequest) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key("OntoBase extraction draft v1");
    for bytes in [
        ctx.snapshot.branch.tenant.0.to_be_bytes().as_slice(),
        ctx.snapshot.branch.name.as_bytes(),
        ctx.principal.as_bytes(),
        ctx.namespace.as_bytes(),
        &epoch.to_be_bytes(),
        &req.target_class.to_be_bytes(),
        &req.passage.to_be_bytes(),
        &req.body_fact.to_be_bytes(),
        req.document.as_slice(),
        req.query.as_bytes(),
        req.idempotency_key.as_bytes(),
    ] {
        frame(&mut h, bytes);
    }
    if let Some(t) = ctx.snapshot.valid_at {
        frame(&mut h, &t.0.to_be_bytes());
    }
    if let Some(v) = &req.vector {
        frame(&mut h, b"dense");
        for x in v {
            h.update(&x.to_bits().to_be_bytes());
        }
    }
    *h.finalize().as_bytes()
}
pub(super) fn seq(digest: &[u8; 32], tag: &[u8]) -> u64 {
    let out = blake3::keyed_hash(digest, tag);
    let mut bytes = [0; 8];
    bytes[3..].copy_from_slice(&out.as_bytes()[..5]);
    u64::from_be_bytes(bytes)
}
pub(super) fn pack(node: NodeId, d: ExtractionDisposition) -> Bytes {
    let mut b = vec![match d {
        ExtractionDisposition::Created => 1,
        ExtractionDisposition::Merged => 2,
        ExtractionDisposition::Pending => 3,
        ExtractionDisposition::Conflict => 4,
    }];
    b.extend(node.to_be_bytes());
    Bytes::from(b)
}
pub(super) fn unpack(r: ActionReceipt) -> Result<ExtractionOutcome> {
    let (tag, id) = r
        .output
        .split_first()
        .ok_or_else(|| invalid("receipt", "truncated"))?;
    let disposition = match tag {
        1 => ExtractionDisposition::Created,
        2 => ExtractionDisposition::Merged,
        3 => ExtractionDisposition::Pending,
        4 => ExtractionDisposition::Conflict,
        _ => return Err(invalid("receipt", "invalid disposition")),
    };
    let subject = NodeId::from_be_bytes(
        id.try_into()
            .map_err(|_| invalid("receipt", "invalid subject"))?,
    )
    .map_err(|e| invalid("subject", e))?;
    Ok(ExtractionOutcome {
        subject,
        disposition,
        commit: r.commit,
    })
}
pub(super) struct Prepared<'a> {
    ctx: &'a AuthContext,
    body: &'a FactRecord,
    original: ExtractionSource,
    policy: ExtractionPolicy,
    digest: [u8; 32],
    writes: WriteBatch,
    origins: BTreeMap<FactId, ExtractionSupport>,
    pub(super) guards: Vec<FactId>,
    prior: Vec<FactRecord>,
}
impl<'a> Prepared<'a> {
    pub(super) fn new(
        ctx: &'a AuthContext,
        body: &'a FactRecord,
        original: ExtractionSource,
        policy: ExtractionPolicy,
        digest: [u8; 32],
    ) -> Self {
        Self {
            ctx,
            body,
            original,
            policy,
            digest,
            writes: WriteBatch::default(),
            origins: Default::default(),
            guards: vec![],
            prior: Vec::new(),
        }
    }
    fn record(&self, s: NodeId, p: PredId, o: EncodedValue) -> Result<FactRecord> {
        let role = [s.to_be_bytes().as_slice(), &p.to_be_bytes(), o.as_bytes()].concat();
        let id = FactId::new(self.ctx.snapshot.branch.tenant.0, seq(&self.digest, &role))
            .map_err(|e| invalid("fact", e))?;
        Ok(FactRecord {
            handle: FactHandle {
                id,
                tenant: self.ctx.snapshot.branch.tenant,
                namespace: self.ctx.namespace.clone(),
                kind: FactKind::Stated,
                trust: TrustTier::ExternalUntrusted,
                policy_tags: Arc::default(),
            },
            subject: s,
            predicate: p,
            object: o,
            valid: self.body.valid,
            confidence: Confidence::ONE,
            props_ref: None,
        })
    }
    fn push(&mut self, kind: ChangeKind, row: FactRecord) {
        self.origins.insert(
            row.handle.id,
            ExtractionSupport {
                source: self.original,
                evidence: self.guards.clone(),
            },
        );
        self.writes.changes.push(FactChange { kind, fact: row });
    }
    pub(super) fn add(
        &mut self,
        s: NodeId,
        p: PredId,
        o: EncodedValue,
        prior: &[FactRecord],
    ) -> Result<()> {
        let mut row = self.record(s, p, o)?;
        let mut publish = true;
        if let Some(old) = prior
            .iter()
            .find(|r| r.predicate == p && r.object == o && r.valid.start() == row.valid.start())
        {
            // An existing primary assertion remains authoritative. Only an existing
            // extraction row may acquire an alternative source, checked before commit.
            self.prior.push(old.clone());
            publish = old.handle.trust == TrustTier::ExternalUntrusted;
            if publish && row.valid != old.valid {
                return Err(Error::PermissionDenied);
            }
            row = old.clone();
        }
        let f = NodeId::Fact(row.handle.id);
        if publish {
            self.push(ChangeKind::Insert, row);
        }
        for (role, node) in [
            (self.policy.source, self.original.passage),
            (self.policy.witness, NodeId::Fact(self.original.body)),
        ] {
            let edge = self.record(f, role, EncodedValue::node(node))?;
            self.push(ChangeKind::Insert, edge);
        }
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn commit(
        self,
        host: &OntoBase,
        ctx: &AuthContext,
        model: &CompiledOntology,
        key: ActionReceiptKey,
        hash: [u8; 32],
        output: Bytes,
        texts: BTreeMap<u64, String>,
        control: ActionControl,
        admission: &Admission,
    ) -> Result<ActionReceipt> {
        control.check()?;
        authorize(host, ctx, &key, &self.prior, &self.writes.changes).await?;
        if !self.prior.is_empty() {
            let roots = host
                .storage()
                .extraction_sources(
                    &ctx.snapshot,
                    &self.prior.iter().map(|r| r.handle.id).collect::<Vec<_>>(),
                )
                .await?;
            if roots.len() != self.prior.len() {
                return Err(Error::PermissionDenied);
            }
            for (r, links) in self.prior.iter().zip(roots) {
                if r.handle.trust == TrustTier::ExternalUntrusted && links.is_empty() {
                    return Err(Error::PermissionDenied);
                }
            }
        }
        check_shapes(host, ctx, model, &self, &texts).await?;
        control.check()?;
        let version = host.catalog().branch_version(&ctx.snapshot.branch).await?;
        if version.head != ctx.snapshot.commit {
            return Err(Error::Conflict {
                expected: ctx.snapshot.commit,
                actual: version.head,
            });
        }
        if version.schema.0 != model.definition().epoch {
            return Err(Error::Fenced);
        }
        let lease = host
            .storage()
            .acquire_write_lease(&version, control.remaining())
            .await?;
        let action = ActionCommit {
            key,
            expected_head: version.head,
            request_hash: hash,
            writes: self.writes,
            output,
            control: control.clone(),
        };
        control.check()?;
        admission.admit();
        let receipt = host
            .storage()
            .commit_extraction(ExtractionCommit {
                action,
                lease,
                texts,
                origins: self.origins,
            })
            .await
            .map_err(|e| match e {
                Error::ConstraintViolations { .. } => Error::ConstraintViolations {
                    violations: Vec::new(),
                },
                other => other,
            })?;
        Admission::default()
            .drive(
                &control,
                host.reasoner()
                    .submit_committed(&ctx.snapshot.branch, receipt.commit),
            )
            .await
            .map_err(|source| Error::SourceCommitted {
                epoch: receipt.commit,
                source: Box::new(source),
            })?;
        Ok(receipt)
    }
}
pub(super) async fn check_shapes(
    host: &OntoBase,
    ctx: &AuthContext,
    model: &CompiledOntology,
    prepared: &Prepared<'_>,
    texts: &BTreeMap<u64, String>,
) -> Result<()> {
    use ontobase_metamodel::validation::{
        ValidationBudget, validate_batch_with_texts, validate_stated_with_texts,
    };
    // Cross-node constraints must also hold in the authorized graph.
    let (visible, _, _) = validate_stated_with_texts(
        model,
        host.storage(),
        ctx,
        host.security(),
        &prepared.writes,
        ValidationBudget::default(),
        texts,
    )
    .await
    .map_err(|e| Error::Backend {
        operation: "validate authorized extraction",
        source: Box::new(e),
    })?;
    if !visible.is_empty() {
        return Err(Error::ConstraintViolations {
            violations: visible,
        });
    }
    let mut history = ctx.snapshot.clone();
    history.valid_at = None;
    let violations = validate_batch_with_texts(
        model,
        host.storage(),
        &history,
        &prepared.writes,
        ValidationBudget::default(),
        Some(texts),
    )
    .await
    .map_err(|e| Error::Backend {
        operation: "validate extraction",
        source: Box::new(e),
    })?;
    if !violations.is_empty() {
        // The complete graph may include private neighbors. Even equal
        // counts or paths can disclose them. Only return an object-local
        // decode diagnostic; graph-wide rejection is deliberately opaque.
        return Err(Error::ConstraintViolations { violations: vec![] });
    }
    Ok(())
}
impl OntoBase {
    #[allow(clippy::too_many_arguments)]
    pub async fn review_extraction(
        &self,
        ctx: &AuthContext,
        policy: &ExtractionPolicy,
        subject: NodeId,
        target: NodeId,
        accept: bool,
        key: &str,
        control: ActionControl,
    ) -> Result<CommitEpoch> {
        let control = control.bounded(Duration::from_secs(30));
        let admission = Admission::default();
        admission
            .drive(
                &control,
                self.review_candidate(
                    ctx,
                    policy,
                    subject,
                    target,
                    accept,
                    key,
                    control.clone(),
                    &admission,
                ),
            )
            .await
    }
    #[allow(clippy::too_many_arguments)]
    async fn review_candidate(
        &self,
        ctx: &AuthContext,
        policy: &ExtractionPolicy,
        subject: NodeId,
        target: NodeId,
        accept: bool,
        key: &str,
        control: ActionControl,
        admission: &Admission,
    ) -> Result<CommitEpoch> {
        let m = model(self, ctx, Some(policy)).await?;
        let same = PredId::new(m.definition().rbox.same_as.ok_or(Error::Unsupported {
            operation: "configured equality role",
        })?);
        let receipt = receipt_key(ctx, "_sys_review_extraction", key);
        authorize(self, ctx, &receipt, &[], &[]).await?;
        let mut h = blake3::Hasher::new_derive_key("OntoBase extraction equality review v1");
        for p in [
            subject.to_be_bytes().as_slice(),
            &target.to_be_bytes(),
            &m.definition().epoch.to_be_bytes(),
            key.as_bytes(),
            &[u8::from(accept)],
            &ctx.snapshot
                .valid_at
                .ok_or(Error::PermissionDenied)?
                .0
                .to_be_bytes(),
        ] {
            frame(&mut h, p);
        }
        let digest = *h.finalize().as_bytes();
        if let Some(saved) = self
            .storage()
            .lookup_action_receipt(&receipt, digest)
            .await?
        {
            let latest = self
                .catalog()
                .read_manifest(&ctx.snapshot.branch, None)
                .await?;
            let mut now = ctx.clone();
            now.snapshot.commit = latest.commit;
            self.security()
                .authorize_receipt_read(&now, &receipt)
                .await?;
            let [passage, id]: &[[u8; 8]; 2] = saved
                .output
                .as_ref()
                .try_into()
                .ok()
                .map(|a: &[u8; 16]| a.as_chunks::<8>().0)
                .and_then(|v| v.try_into().ok())
                .ok_or(Error::PermissionDenied)?;
            source(
                self,
                &now,
                ExtractionSource {
                    passage: NodeId::from_be_bytes(*passage)
                        .map_err(|_| Error::PermissionDenied)?,
                    body: FactId::from_be_bytes(*id).map_err(|_| Error::PermissionDenied)?,
                },
                &m,
            )
            .await?;
            return Ok(saved.commit);
        }
        let original = subject_rows(self.storage(), &ctx.snapshot, subject, &control).await?;
        let selected = if accept { policy.pending } else { same };
        let pair = original
            .iter()
            .filter(|r| r.predicate == selected && r.object == EncodedValue::node(target))
            .collect::<Vec<_>>();
        let [candidate] = pair.as_slice() else {
            return Err(Error::PermissionDenied);
        };
        if !self
            .security()
            .filter_facts(ctx, std::slice::from_ref(&candidate.handle))
            .await?
            .contains(0)
        {
            return Err(Error::PermissionDenied);
        }
        let roots = self
            .storage()
            .extraction_supports(&ctx.snapshot, &[candidate.handle.id])
            .await?;
        let [sources] = roots.as_slice() else {
            return Err(Error::PermissionDenied);
        };
        let [proof] = sources.as_slice() else {
            return Err(Error::PermissionDenied);
        };
        let origin = &proof.source;
        let body = source(self, ctx, *origin, &m).await?;
        let mut tx = Prepared::new(ctx, &body, *origin, *policy, digest);
        tx.guards = proof.evidence.clone();
        tx.prior.push((*candidate).clone());
        tx.push(ChangeKind::Retract, (*candidate).clone());
        if accept {
            if original
                .iter()
                .any(|r| r.predicate == same && r.object == EncodedValue::node(target))
            {
                return Err(Error::PermissionDenied);
            }
            tx.add(subject, same, EncodedValue::node(target), &[])?;
        }
        let output =
            Bytes::from([origin.passage.to_be_bytes(), origin.body.to_be_bytes()].concat());
        Ok(tx
            .commit(
                self,
                ctx,
                &m,
                receipt,
                digest,
                output,
                BTreeMap::new(),
                control,
                admission,
            )
            .await?
            .commit)
    }
}
