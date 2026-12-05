//! Append-only episodes and schema-decoded semantic or procedural candidates.
use super::*;
use ontobase_id::EntityId;
use ontobase_metamodel::{CompiledOntology, Datatype, Literal, OntologyDefinition};
use std::collections::BTreeSet;

pub use ontobase_memory::tiers::*;
pub(super) fn meta_key(id: FactId) -> Bytes {
    Bytes::from([MEMORY_DESCRIPTOR_PREFIX, &id.to_be_bytes()].concat())
}
fn descriptor(id: FactId, tier: &MemoryTier) -> Result<MemoryCheckpointUpdate> {
    Ok(MemoryCheckpointUpdate {
        key: meta_key(id),
        expected: None,
        revision: 1,
        value: tier.encode()?,
    })
}
fn time(d: &mut Digest, valid: ValidInterval) {
    d.add(&valid.start().0.to_be_bytes());
    d.add(
        valid
            .end()
            .as_ref()
            .map(|v| v.0.to_be_bytes())
            .as_slice()
            .as_flattened(),
    );
}
struct Target<'a> {
    ctx: &'a AuthContext,
    valid: ValidInterval,
    tags: &'a Arc<PolicyTagSet>,
}
impl Target<'_> {
    fn row(
        &self,
        id: FactId,
        subject: NodeId,
        predicate: PredId,
        object: EncodedValue,
    ) -> FactRecord {
        FactRecord {
            handle: FactHandle {
                id,
                tenant: self.ctx.snapshot.branch.tenant,
                namespace: self.ctx.namespace.clone(),
                kind: FactKind::Stated,
                trust: TrustTier::ExternalUntrusted,
                policy_tags: self.tags.clone(),
            },
            subject,
            predicate,
            object,
            valid: self.valid,
            confidence: Confidence::ONE,
            props_ref: None,
        }
    }
}
fn insert(row: FactRecord) -> FactChange {
    FactChange {
        kind: ChangeKind::Insert,
        fact: row,
    }
}
fn reserved_role(def: &OntologyDefinition, p: PredId) -> bool {
    let p = p.get();
    Some(p) == def.rbox.same_as
        || p == def.abox.type_predicate
        || def.functional_at_time.contains(&p)
        || def
            .extraction
            .is_some_and(|m| [m.pending, m.conflict, m.source, m.witness, m.identity].contains(&p))
}
impl OntoBase {
    pub(super) async fn memory_model(
        &self,
        ctx: &AuthContext,
        schema: SchemaEpoch,
    ) -> Result<CompiledOntology> {
        let b = self
            .catalog()
            .read_ontology(ctx.snapshot.branch.tenant, schema)
            .await?
            .ok_or(Error::Unsupported {
                operation: "published memory schema",
            })?;
        if b.len() > 8 << 20 {
            return Err(invalid("memory schema", "model exceeds byte budget"));
        }
        let def = OntologyDefinition::from_bytes(&b).map_err(|e| invalid("memory schema", e))?;
        if def.epoch != schema.0 {
            return Err(Error::Fenced);
        }
        def.compile(Default::default())
            .map_err(|e| invalid("memory schema", e))
    }
    pub async fn append_episode(
        &self,
        ctx: &AuthContext,
        episode: &Episode,
        control: ActionControl,
    ) -> Result<ActionReceipt> {
        let control = control.bounded(Duration::from_secs(30));
        control.check()?;
        if episode.session.is_empty()
            || episode.session.len() > LIMIT
            || episode.event.is_empty()
            || episode.event.len() > LIMIT
            || episode.text.is_empty()
            || episode.text.len() > 1 << 20
            || episode.links.len() > LIMIT
        {
            return Err(invalid(
                "episode",
                "invalid event identity, text or link budget",
            ));
        }
        let op = "_sys_memory_episode_v1";
        let version = self
            .memory_version(ctx, episode.generation, episode.schema)
            .await?;
        let mut current = ctx.clone();
        current.snapshot.commit = version.head;
        self.security()
            .authorize_action_effects(&current, &spec(op), &[], &[])
            .await?;
        // A session's producer may fail over to another authorized principal.
        // The source event identity survives producer and schema changes.
        let mut identity = Digest(blake3::Hasher::new_derive_key("OntoBase memory episode v1"));
        identity.add(&ctx.snapshot.branch.tenant.0.to_be_bytes());
        identity.add(ctx.snapshot.branch.name.as_bytes());
        identity.add(&episode.generation.to_be_bytes());
        identity.add(ctx.namespace.as_bytes());
        identity.add(episode.session.as_bytes());
        identity.add(episode.event.as_bytes());
        let event_id = identity.finish();
        let key = blake3::Hash::from(event_id).to_hex().to_string();
        let passage = NodeId::Entity(
            EntityId::new(
                ctx.snapshot.branch.tenant.0,
                fact_id(ctx, &event_id, b"passage")?.sequence(),
            )
            .map_err(|e| invalid("passage", e))?,
        );
        time(&mut identity, episode.valid);
        identity.add(&episode.schema.0.to_be_bytes());
        identity.add(&episode.body_predicate.to_be_bytes());
        identity.add(&episode.model_id.to_be_bytes());
        identity.add(episode.text.as_bytes());
        identity.tags(&episode.policy_tags);
        let links: BTreeSet<_> = episode
            .links
            .iter()
            .map(|l| (l.predicate, l.entity, l.witness))
            .collect();
        for (p, n, w) in &links {
            identity.add(&p.to_be_bytes());
            identity.add(&n.to_be_bytes());
            identity.add(&w.to_be_bytes());
        }
        let caller_key = receipt_key(ctx, op, &key);
        let txn = Command {
            key: ActionReceiptKey {
                principal: "_sys_memory_session_v1".into(),
                ..caller_key.clone()
            },
            hash: identity.finish(),
            version,
            control,
        };
        let body = fact_id(ctx, &event_id, b"body")?;
        let descriptor = self
            .storage()
            .memory_descriptors(&current.snapshot, &[body])
            .await?;
        let [existing] = descriptor.as_slice() else {
            return Err(Error::PermissionDenied);
        };
        if existing.is_some() {
            // The shared logical key is not a read capability. Check the
            // current visible assertion before disclosing a receipt/conflict.
            let rows = self
                .memory_evidence(&current, &[body].into_iter().collect())
                .await?;
            if rows.is_empty() {
                return Err(Error::PermissionDenied);
            }
            self.security()
                .authorize_action_effects(&current, &spec(op), &rows, &[])
                .await?;
            self.security()
                .authorize_receipt_read(&current, &caller_key)
                .await?;
            let r = self
                .storage()
                .lookup_memory_receipt(&txn.key, txn.hash)
                .await?
                .ok_or(Error::IdempotencyConflict)?;
            return self.memory_entail(&current, r, &txn.control).await;
        }
        let target = Target {
            ctx,
            valid: episode.valid,
            tags: &episode.policy_tags,
        };
        let mut payload = Payload::default();
        let model = self.memory_model(ctx, episode.schema).await?;
        if reserved_role(model.definition(), episode.body_predicate)
            || !matches!(
                model
                    .definition()
                    .tbox
                    .predicates
                    .get(&episode.body_predicate.get())
                    .map(|p| &p.datatype),
                Some(Datatype::Utf8)
            )
        {
            return Err(invalid(
                "episode body",
                "expected a UTF-8 predicate in this schema",
            ));
        }
        let value = crate::extraction::encoded(
            self.storage(),
            &ctx.snapshot.branch,
            &mut payload.texts,
            &Datatype::Utf8,
            &Literal::Utf8(episode.text.to_string()),
        )
        .await?;
        let body_row = target.row(body, passage, episode.body_predicate, value);
        payload.writes.changes.push(insert(body_row.clone()));
        payload.media.nodes.push((passage, true));
        payload.media.fields.push(FieldChange {
            fact: body_row,
            model_id: episode.model_id,
            format: FieldFormat::Text,
            value: Some(FieldValue::Text(episode.text.clone())),
        });
        let witnesses = links.iter().map(|l| l.2).collect::<BTreeSet<_>>();
        let visible = self.memory_evidence(ctx, &witnesses).await?;
        for (p, n, w) in links {
            if reserved_role(model.definition(), p)
                || !model
                    .definition()
                    .tbox
                    .predicates
                    .get(&p.get())
                    .is_some_and(|role| role.datatype == Datatype::Node)
            {
                return Err(invalid(
                    "episode link",
                    "expected an ordinary node-valued predicate",
                ));
            }
            if !visible
                .iter()
                .any(|f| f.handle.id == w && (f.subject == n || f.object == EncodedValue::node(n)))
            {
                return Err(Error::PermissionDenied);
            }
            let id = fact_id(
                ctx,
                &event_id,
                &[p.to_be_bytes().as_slice(), &n.to_be_bytes()].concat(),
            )?;
            let proof = ExtractionSupport {
                source: ExtractionSource { passage, body },
                evidence: vec![w],
            };
            let ps = payload.origins.entry(id).or_default();
            if ps.is_empty() {
                payload.writes.changes.push(insert(target.row(
                    id,
                    passage,
                    p,
                    EncodedValue::node(n),
                )))
            }
            ps.push(proof);
        }
        payload.checkpoint = Some(MemoryCheckpointUpdate {
            key: meta_key(body),
            expected: None,
            revision: 1,
            value: MemoryTier::Episodic {
                model_id: episode.model_id,
            }
            .encode()?,
        });
        payload.output = Bytes::from([passage.to_be_bytes(), body.to_be_bytes()].concat());
        self.memory_shapes(ctx, &model, &payload).await?;
        self.publish_memory(ctx, txn, payload).await
    }
    async fn memory_shapes(
        &self,
        ctx: &AuthContext,
        model: &CompiledOntology,
        p: &Payload,
    ) -> Result<()> {
        let (violations, _, _) = ontobase_metamodel::validation::validate_stated_with_texts(
            model,
            self.storage(),
            ctx,
            self.security(),
            &p.writes,
            Default::default(),
            &p.texts,
        )
        .await
        .map_err(|e| invalid("memory shapes", e))?;
        if !violations.is_empty() {
            return Err(Error::ConstraintViolations { violations: vec![] });
        }
        Ok(())
    }
    /// Withdraw or shorten the Stated body and its exact media version atomically.
    /// Links and consolidated conclusions retain their independent source proofs.
    pub async fn end_episode(
        &self,
        ctx: &AuthContext,
        source: ExtractionSource,
        end: Option<TimestampNs>,
        key: &str,
        control: ActionControl,
    ) -> Result<ActionReceipt> {
        let op = "_sys_memory_episode_end_v1";
        let version = self.catalog().branch_version(&ctx.snapshot.branch).await?;
        let mut current = ctx.clone();
        current.snapshot.commit = version.head;
        self.security()
            .authorize_action_effects(&current, &spec(op), &[], &[])
            .await?;
        let mut d = Digest::new(ctx, version.generation, version.schema, op, key)?;
        d.add(&source.passage.to_be_bytes());
        d.add(&source.body.to_be_bytes());
        d.add(end.map(|t| t.0.to_be_bytes()).as_slice().as_flattened());
        let txn = Command {
            key: receipt_key(ctx, op, key),
            hash: d.finish(),
            version,
            control,
        };
        if let Some(r) = self.replay_memory(&current, &txn).await? {
            return Ok(r);
        }
        let mut prior = self
            .memory_evidence(ctx, &[source.body].into_iter().collect())
            .await?;
        let Some(mut fact) = prior.pop() else {
            return Err(Error::PermissionDenied);
        };
        if !prior.is_empty() || fact.subject != source.passage {
            return Err(Error::PermissionDenied);
        }
        let descriptor = self
            .storage()
            .memory_checkpoint(&txn.version, &meta_key(source.body))
            .await?
            .ok_or(Error::PermissionDenied)?;
        let [1, rest @ ..] = descriptor.value.as_ref() else {
            return Err(Error::PermissionDenied);
        };
        let model_id = u32::from_be_bytes(
            rest.try_into()
                .map_err(|_| invalid("episode", "invalid model id"))?,
        );
        let mut payload = Payload {
            prior: vec![fact.clone()],
            ..Default::default()
        };
        let (kind, value) = if let Some(end) = end {
            if fact.valid.end().is_some_and(|old| old < end) {
                return Err(Error::MemoryTimelineConflict);
            }
            fact.valid = ValidInterval::new(fact.valid.start(), Some(end))?;
            let text: Arc<str> = match fact.object.decode(None).map_err(|e| invalid("body", e))? {
                ontobase_id::Value::ShortStr(s) => s.into(),
                ontobase_id::Value::DictRef(id) => self
                    .storage()
                    .resolve_text(&ctx.snapshot.branch, id)
                    .await?
                    .into(),
                _ => return Err(invalid("body", "expected UTF-8 witness")),
            };
            (ChangeKind::Insert, Some(FieldValue::Text(text)))
        } else {
            (ChangeKind::Retract, None)
        };
        payload.writes.changes.push(FactChange {
            kind,
            fact: fact.clone(),
        });
        payload.media.fields.push(FieldChange {
            fact,
            model_id,
            format: FieldFormat::Text,
            value,
        });
        self.publish_memory(ctx, txn, payload).await
    }
    pub async fn consolidate_memory(
        &self,
        ctx: &AuthContext,
        job: &Consolidation,
        control: ActionControl,
    ) -> Result<ActionReceipt> {
        let control = control.bounded(Duration::from_secs(30));
        control.check()?;
        if job.version == 0
            || matches!(job.tier, MemoryTier::Episodic { .. })
            || job.origins.is_empty()
            || job.document.len() > 1 << 20
        {
            return Err(invalid(
                "consolidation",
                "expected a versioned, sourced, bounded candidate",
            ));
        }
        let op = "_sys_memory_consolidate_v1";
        let version = self.memory_version(ctx, job.generation, job.schema).await?;
        let mut current = ctx.clone();
        current.snapshot.commit = version.head;
        self.security()
            .authorize_action_effects(&current, &spec(op), &[], &[])
            .await?;
        self.security()
            .authorize_grammar(&current, job.class)
            .await?;
        let model = self.memory_model(ctx, job.schema).await?;
        let fields = model
            .decode_extraction(u64::from_be_bytes(job.class.to_be_bytes()), &job.document)
            .map_err(|e| invalid("consolidation candidate", e))?;
        let [value] = fields
            .get(&job.predicate.get())
            .map(Vec::as_slice)
            .unwrap_or_default()
        else {
            return Err(invalid("consolidation field", "expected one decoded value"));
        };
        let def = model.definition();
        if let MemoryTier::Procedural { catalog_object, .. } = &job.tier
            && !def
                .actions
                .iter()
                .any(|a| a.name == catalog_object.as_ref())
            && !def
                .tbox
                .classes
                .values()
                .any(|c| c == catalog_object.as_ref())
            && !def
                .tbox
                .predicates
                .values()
                .any(|p| p.name == catalog_object.as_ref())
        {
            return Err(invalid(
                "template",
                "undefined catalog object in the pinned schema",
            ));
        }
        if reserved_role(def, job.predicate) {
            return Err(invalid("consolidation field", "reserved role"));
        }
        let mut payload = Payload::default();
        let datatype = &def
            .tbox
            .predicates
            .get(&job.predicate.get())
            .ok_or_else(|| invalid("consolidation predicate", "undefined"))?
            .datatype;
        let object = crate::extraction::encoded(
            self.storage(),
            &ctx.snapshot.branch,
            &mut payload.texts,
            datatype,
            value,
        )
        .await?;
        let origins = normalize(&job.origins)?;
        self.require_memory_sources(&current, &origins).await?;
        // Identity is a canonical conclusion independent of the job key and evidence.
        let mut d = Digest(blake3::Hasher::new_derive_key(
            "OntoBase memory conclusion v1",
        ));
        d.add(&ctx.snapshot.branch.tenant.0.to_be_bytes());
        d.add(ctx.snapshot.branch.name.as_bytes());
        d.add(&job.generation.to_be_bytes());
        d.add(ctx.namespace.as_bytes());
        d.tags(&job.policy_tags);
        d.add(&job.tier.encode()?);
        d.add(&job.subject.to_be_bytes());
        d.add(&job.predicate.to_be_bytes());
        d.add(object.as_bytes());
        time(&mut d, job.valid);
        let target = fact_id(ctx, &d.finish(), b"conclusion")?;
        let mut command_hash = Digest::new(ctx, job.generation, job.schema, op, &job.key)?;
        command_hash.add(&d.finish());
        command_hash.add(&job.source_epoch.0.to_be_bytes());
        command_hash.add(&job.version.to_be_bytes());
        command_hash.add(&job.class.to_be_bytes());
        command_hash.add(&job.document);
        command_hash.origins(&origins);
        let txn = Command {
            version,
            key: receipt_key(ctx, op, &job.key),
            hash: command_hash.finish(),
            control,
        };
        if let Some(r) = self.replay_memory(&current, &txn).await? {
            return Ok(r);
        }
        if ctx.snapshot.commit != job.source_epoch || job.source_epoch != txn.version.head {
            return Err(Error::Conflict {
                expected: job.source_epoch,
                actual: txn.version.head,
            });
        }
        let t = Target {
            ctx,
            valid: job.valid,
            tags: &job.policy_tags,
        };
        let row = t.row(target, job.subject, job.predicate, object);
        // A derived row must never add a proof to an independently asserted row
        // sharing its physical key. History reads include records outside this instant.
        let mut history = ctx.snapshot.clone();
        history.valid_at = None;
        let key = SpoKey {
            kind: FactKind::Stated,
            subject: row.subject,
            predicate: row.predicate,
            object: row.object,
        };
        let mut rows = self
            .storage()
            .scan_spo(
                SpoRange {
                    start: std::ops::Bound::Included(key.clone()),
                    end: std::ops::Bound::Included(key),
                },
                history,
            )
            .await?;
        let mut visited = 0;
        while let Some(prior) = std::future::poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
            txn.control.check()?;
            visited += 1;
            if visited > LIMIT {
                return Err(invalid("consolidation history", "row budget exceeded"));
            }
            let prior = prior?.fact;
            if prior.valid.start() == row.valid.start() {
                if prior.handle != row.handle
                    || prior.valid != row.valid
                    || self
                        .storage()
                        .memory_checkpoint(&txn.version, &meta_key(target))
                        .await?
                        .is_none()
                {
                    return Err(Error::PermissionDenied);
                }
                payload.prior.push(prior);
            }
        }
        payload.writes.changes.push(insert(row));
        payload.origins.insert(target, origins);
        payload.checkpoint = Some(descriptor(target, &job.tier)?);
        payload.output = Bytes::copy_from_slice(&target.to_be_bytes());
        self.memory_shapes(ctx, &model, &payload).await?;
        self.publish_memory(ctx, txn, payload).await
    }
}
