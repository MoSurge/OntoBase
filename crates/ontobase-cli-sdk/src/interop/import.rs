use super::*;
use crate::{
    mcp::CallCancel,
    rdf::profile::{self, Assertion},
    wire,
};
use ontobase_id::{EntityId, Value};
use ontobase_runtime::OntoBase;
use std::{collections::BTreeSet, sync::Arc};
#[cfg(test)]
#[path = "import_crash.rs"]
mod crash_tests;

fn hash_field(h: &mut blake3::Hasher, v: &[u8]) {
    h.update(&(v.len() as u64).to_be_bytes());
    h.update(v);
}
fn request_hash(
    ctx: &AuthContext,
    fmt: Format,
    input: &[u8],
    base: Option<&str>,
    key: &str,
) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key("OntoBase/import-rdf/v1");
    for v in [
        &ctx.snapshot.branch.tenant.0.to_be_bytes()[..],
        ctx.snapshot.branch.name.as_bytes(),
        ctx.principal.as_bytes(),
        ctx.namespace.as_bytes(),
        key.as_bytes(),
        match fmt {
            Format::NTriples => b"nt",
            Format::Turtle => b"ttl",
            Format::JsonLd => b"jsonld",
        },
        base.unwrap_or_default().as_bytes(),
        input,
    ] {
        hash_field(&mut h, v);
    }
    for t in &ctx.policy_tags {
        hash_field(&mut h, t.as_bytes());
    }
    *h.finalize().as_bytes()
}

#[derive(Default)]
struct Resources {
    ids: BTreeMap<Term, NodeId>,
    registered: BTreeMap<NodeId, Term>,
    fresh: BTreeSet<NodeId>,
}
impl Resources {
    fn remember(&mut self, t: &Term, n: NodeId) -> Result<()> {
        if self.ids.insert(t.clone(), n).is_some_and(|v| v != n)
            || self
                .registered
                .insert(n, t.clone())
                .is_some_and(|v| v != *t)
        {
            return Err(Error::PermissionDenied.into());
        }
        Ok(())
    }
    fn node(
        &mut self,
        t: &Term,
        model: &Model<'_>,
        tenant: TenantId,
        document: &[u8; 32],
        at: Span,
    ) -> Result<NodeId> {
        if let Some(id) = self.ids.get(t) {
            return Ok(*id);
        }
        let seq = match t {
            Term::Iri(s) => {
                if let Some(id) = model.classes.get(s.as_str()) {
                    return Ok(*id);
                }
                sequence(&[b"named", s.as_bytes()])
            }
            Term::Blank(s) => sequence(&[b"blank", document, s.as_bytes()]),
            Term::Literal { .. } => return Err(bind_err(at, "expected a resource")),
        };
        let n = NodeId::Entity(
            EntityId::new(tenant.0, seq).map_err(|_| bind_err(at, "resource identity"))?,
        );
        self.remember(t, n)?;
        self.fresh.insert(n);
        Ok(n)
    }
    fn load(&mut self, f: &FactRecord, stored: &Stored) -> Result<()> {
        // Blank node labels belong exclusively to the input document.
        if matches!(stored.triple.subject, Term::Iri(_)) {
            self.remember(&stored.triple.subject, f.subject)?;
        }
        if let (Term::Iri(_), Ok(Value::Node(n))) = (&stored.triple.object, f.object.decode(None)) {
            self.remember(&stored.triple.object, n)?;
        }
        Ok(())
    }
}
fn store_blank(t: &mut Term, salt: &str) {
    if let Term::Blank(name) = t {
        *name = format!("doc{salt}_{name}");
    }
}
struct Binder<'a> {
    model: Model<'a>,
    resources: Resources,
    host: &'a OntoBase,
    ctx: &'a AuthContext,
    document: [u8; 32],
    salt: String,
    texts: BTreeMap<u64, String>,
    policies: BTreeMap<String, Arc<str>>,
}
impl Binder<'_> {
    async fn bind(
        &mut self,
        item: &Assertion,
    ) -> Result<(ReasoningTriple, PolicyTagSet, ValidInterval, Confidence)> {
        let (pred, ty) = self
            .model
            .predicates
            .get(item.triple.predicate.as_str())
            .copied()
            .ok_or_else(|| bind_err(item.span, "unregistered predicate"))?;
        let tenant = self.ctx.snapshot.branch.tenant;
        let s = self.resources.node(
            &item.triple.subject,
            &self.model,
            tenant,
            &self.document,
            item.span,
        )?;
        let o = &item.triple.object;
        let obj = match (ty, o) {
            (Datatype::Node, Term::Iri(class))
                if pred.get() == self.model.schema.abox.type_predicate =>
            {
                EncodedValue::node(
                    *self
                        .model
                        .classes
                        .get(class.as_str())
                        .ok_or_else(|| bind_err(item.span, "unregistered class"))?,
                )
            }
            (Datatype::Node, _) if pred.get() != self.model.schema.abox.type_predicate => {
                EncodedValue::node(self.resources.node(
                    o,
                    &self.model,
                    tenant,
                    &self.document,
                    item.span,
                )?)
            }
            (_, Term::Literal { lexical, datatype }) => {
                let scale = match ty {
                    Datatype::Decimal128 { scale } => Some(
                        DecimalScale::new(scale)
                            .map_err(|_| bind_err(item.span, "invalid predicate scale"))?,
                    ),
                    _ => None,
                };
                use rdf::LiteralValue::*;
                match (
                    ty,
                    rdf::literal_value(lexical, datatype, scale)
                        .map_err(|m| bind_err(item.span, m))?,
                ) {
                    (Datatype::Int64, Integer(n)) => EncodedValue::int64(n),
                    (Datatype::Float64, Double(v)) => EncodedValue::float64(v),
                    (Datatype::Bool, Bool(v)) => EncodedValue::boolean(v),
                    (Datatype::Decimal128 { .. }, Decimal(v)) => EncodedValue::decimal128(v, scale)
                        .map_err(|_| bind_err(item.span, "decimal encoding"))?,
                    (Datatype::TimestampNs, DateTime(v)) => EncodedValue::timestamp_ns(v),
                    (Datatype::Utf8, String(v)) => {
                        wire::decode_value(
                            &serde_json::json!({"text":v}),
                            &ty,
                            self.host.storage(),
                            &self.ctx.snapshot.branch,
                            wire::TextMode::Overlay(&mut self.texts),
                        )
                        .await?
                    }
                    _ => {
                        return Err(bind_err(
                            item.span,
                            "literal datatype does not match predicate",
                        ));
                    }
                }
            }
            _ => return Err(bind_err(item.span, "object does not match predicate range")),
        };
        let triple = ReasoningTriple {
            subject: s,
            predicate: pred,
            object: obj,
        };
        let Some(m) = &item.metadata else {
            return Ok((
                triple,
                Default::default(),
                ValidInterval::ALL,
                Confidence::ONE,
            ));
        };
        if m.namespace != self.ctx.namespace.as_ref() {
            return Err(Error::PermissionDenied.into());
        }
        let tags = m
            .policy_refs
            .iter()
            .map(|iri| {
                self.policies
                    .get(iri)
                    .cloned()
                    .ok_or(Error::PermissionDenied)
            })
            .collect::<ontobase_traits::Result<_>>()?;
        Ok((
            triple,
            tags,
            ValidInterval::new(TimestampNs(m.valid_start), m.valid_end.map(TimestampNs))?,
            Confidence::from_bits(m.confidence_bits)?,
        ))
    }
    fn stored(&self, item: &Assertion) -> Result<Bytes> {
        let mut triple = item.triple.clone();
        store_blank(&mut triple.subject, &self.salt);
        store_blank(&mut triple.object, &self.salt);
        let mut metadata = item.metadata.clone();
        if let Some(m) = &mut metadata {
            store_blank(&mut m.id, &self.salt);
            if let Some(s) = &mut m.source {
                store_blank(s, &self.salt);
            }
            for p in &mut m.premises {
                store_blank(p, &self.salt);
            }
        }
        Stored {
            version: 1,
            triple,
            metadata,
        }
        .encode()
    }
}

pub async fn import_rdf(
    db: &Embedded,
    ctx: &AuthContext,
    format: Format,
    input: &[u8],
    base: Option<&str>,
    key: &str,
    cancel: &CallCancel,
) -> Result<ActionReceipt> {
    check_ctx(db, ctx)?;
    rdf::check_input_size(input)?;
    if key.is_empty() || key.len() > 256 || base.is_some_and(|s| s.is_empty() || s.len() > 4096) {
        return Err(crate::invalid("import-rdf", "request bounds").into());
    }
    let control = cancel.write_control();
    control.check()?;
    let _guard = db.admit_write(cancel).await?;
    let host = db.host();
    let request = ActionReceiptKey {
        branch: ctx.snapshot.branch.clone(),
        principal: ctx.principal.clone(),
        namespace: ctx.namespace.clone(),
        action: "import-rdf/v1".into(),
        key: key.into(),
    };
    let digest = request_hash(ctx, format, input, base, key);
    host.protected_security()
        .authorize_receipt_read(ctx, &request)
        .await?;
    let spec = ActionSpec {
        name: "import-rdf".into(),
        risk: ActionRisk::AutoCommit,
    };
    host.protected_security()
        .authorize_action_effects(ctx, &spec, &[], &[])
        .await?;
    let evidence = host.storage().protected_evidence_v1()?;
    evidence.check_snapshot(&ctx.snapshot).await?;
    if let Some(receipt) = host.storage().lookup_rdf_receipt(&request, digest).await? {
        return Ok(receipt);
    }
    let version = host.catalog().branch_version(&ctx.snapshot.branch).await?;
    if version.head != ctx.snapshot.commit {
        return Err(Error::Conflict {
            expected: ctx.snapshot.commit,
            actual: version.head,
        }
        .into());
    }
    let assertions = profile::decode(&rdf::parse(format, input, base)?)?;
    let schema = db.model_at(Some(version.head)).await?;
    let model = Model::new(&schema)?;
    let mut b = Binder {
        model,
        resources: Default::default(),
        host: &host,
        ctx,
        document: digest,
        salt: blake3::Hash::from_bytes(digest).to_hex().to_string(),
        texts: BTreeMap::new(),
        policies: ctx
            .policy_tags
            .iter()
            .map(|t| (policy_iri(t), t.clone()))
            .collect(),
    };
    let mut history = ctx.clone();
    history.snapshot.valid_at = None;
    let mut session = db.rdf_session(history, budget()).await?;
    let graph = session.materialize(&BTreeSet::new()).await?;
    for f in &graph.stated {
        if let Some(raw) = graph.terms.get(&f.handle.id) {
            b.resources.load(f, &Stored::load(raw)?)?;
        }
    }
    let mut members = Vec::new();
    let mut references = BTreeMap::new();
    let mut claims = Vec::new();
    let mut bytes = 0usize;
    for (ordinal, item) in assertions.iter().enumerate() {
        control.check()?;
        let (t, tags, valid, confidence) = b.bind(item).await?;
        if let Some(meta) = &item.metadata
            && meta.kind == FactKind::Inferred
        {
            claims.push((item, t, valid, confidence));
            continue;
        }
        if schema.functional_at_time.contains(&t.predicate.get()) {
            return Err(Error::Unsupported {
                operation: "independent RDF members of managed slots",
            }
            .into());
        }
        let id = FactId::new(
            ctx.snapshot.branch.tenant.0,
            sequence(&[b"assertion", &digest, &(ordinal as u64).to_be_bytes()]),
        )
        .map_err(|_| bind_err(item.span, "assertion identity"))?;
        if let Some(meta) = &item.metadata {
            references.insert(meta.id.clone(), id);
        }
        let terms = b.stored(item)?;
        bytes = bytes.saturating_add(terms.len() + 256);
        if bytes > rdf::MAX_DOCUMENT {
            return Err(bind_err(item.span, "member journal byte budget"));
        }
        let handle = FactHandle {
            id,
            tenant: ctx.snapshot.branch.tenant,
            namespace: ctx.namespace.clone(),
            kind: FactKind::Stated,
            trust: TrustTier::ExternalUntrusted,
            policy_tags: Arc::new(tags),
        };
        members.push(RdfMemberChange {
            terms,
            change: FactChange {
                kind: ChangeKind::Insert,
                fact: FactRecord {
                    handle,
                    subject: t.subject,
                    predicate: t.predicate,
                    object: t.object,
                    valid,
                    confidence,
                    props_ref: None,
                },
            },
        });
    }
    let effects = members.iter().map(|m| m.change.clone()).collect::<Vec<_>>();
    host.protected_security()
        .authorize_action_effects(ctx, &spec, &[], &effects)
        .await?;
    if !claims.is_empty() {
        let preds = claims.iter().map(|(_, t, _, _)| t.predicate).collect();
        let preview = session.preview(&members, &preds).await?;
        for (item, triple, valid, confidence) in claims {
            let metadata = item
                .metadata
                .as_ref()
                .ok_or_else(|| bind_err(item.span, "missing inferred metadata"))?;
            let leaves = metadata
                .premises
                .iter()
                .map(|p| {
                    references
                        .get(p)
                        .copied()
                        .ok_or_else(|| bind_err(item.span, "unknown source premise"))
                })
                .collect::<Result<BTreeSet<_>>>()?;
            let mut covers = Vec::new();
            for slice in preview.proofs.iter().filter(|s| s.triple == triple) {
                control.check()?;
                if slice
                    .explanation
                    .proofs
                    .iter()
                    .zip(slice.confidence.iter())
                    .any(|(proof, score)| {
                        *score == confidence
                            && proof.leaves.iter().copied().collect::<BTreeSet<_>>() == leaves
                    })
                    && let Some(part) = valid.intersection(slice.valid)
                {
                    covers.push(part);
                }
            }
            for (row, path) in &preview.rewrites {
                control.check()?;
                if (row.subject, row.predicate, row.object)
                    == (triple.subject, triple.predicate, triple.object)
                    && row.confidence == confidence
                    && std::iter::once(row.handle.id)
                        .chain(path.iter().map(|h| h.id))
                        .collect::<BTreeSet<_>>()
                        == leaves
                    && let Some(part) = valid.intersection(row.valid)
                {
                    covers.push(part);
                }
            }
            if ValidInterval::union(covers) != [valid] {
                return Err(bind_err(
                    item.span,
                    "inferred claim has no matching authorized proof",
                ));
            }
        }
    }
    control.check()?;
    let member_ids = members
        .iter()
        .map(|m| m.change.fact.handle.id)
        .collect::<Vec<_>>();
    evidence.check_ids(&ctx.snapshot, &member_ids).await?;
    let lease = host
        .storage()
        .acquire_write_lease(&version, control.remaining())
        .await?;
    let commit = RdfCommit {
        lease,
        texts: b.texts,
        fresh_nodes: b.resources.fresh,
        members,
        action: ActionCommit {
            key: request,
            request_hash: digest,
            expected_head: version.head,
            writes: Default::default(),
            output: Bytes::from_static(b"{}"),
            control,
        },
    };
    #[cfg(test)]
    crash_tests::interrupt("before");
    let receipt = host.storage().commit_rdf(commit).await?;
    #[cfg(test)]
    crash_tests::interrupt("after");
    host.reasoner()
        .submit_committed(&ctx.snapshot.branch, receipt.commit)
        .await
        .map_err(|source| Error::SourceCommitted {
            epoch: receipt.commit,
            source: Box::new(source),
        })?;
    Ok(receipt)
}
