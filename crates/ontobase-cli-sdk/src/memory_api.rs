//! Version-one transport operations for the injected memory stack.
//! Producer bindings are issued by a trusted process. Their raw archive is
//! selected at startup and cannot be changed by a request.
mod spool;
use crate::{invalid, wire};
use ontobase_runtime::{OntoBase, memory::*, memory_stream::*};
use ontobase_traits::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, RwLock},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalStreamConfig {
    pub partition: String,
    pub subject: String,
    pub predicate: String,
    pub on_hex: String,
    pub unit: String,
    pub version: u64,
    pub low: i64,
    pub high: i64,
    pub window_ns: i64,
    pub enter_ns: i64,
    pub recover_ns: i64,
    pub sample_period_ns: i64,
    pub max_sample_gap: i64,
    pub max_window_samples: u32,
    pub checkpoint_every: u32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EpisodeRoot {
    pub passage: String,
    pub body: String,
    pub evidence: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkedEntity {
    pub predicate: String,
    pub entity: String,
    pub witness: String,
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum MemoryRequest {
    SlotTransition {
        subject: String,
        predicate: String,
        at_ns: String,
        value_hex: Option<String>,
        key: String,
    },
    EpisodeAppend {
        session: String,
        event: String,
        start_ns: String,
        end_ns: Option<String>,
        predicate: String,
        model_id: u32,
        text: String,
        links: Vec<LinkedEntity>,
    },
    EpisodeEnd {
        passage: String,
        body: String,
        end_ns: Option<String>,
        key: String,
    },
    MemoryConsolidate {
        subject: String,
        class: String,
        predicate: String,
        version: u64,
        key: String,
        document: Value,
        start_ns: String,
        end_ns: Option<String>,
        sources: Vec<EpisodeRoot>,
        catalog_template: Option<String>,
    },
    MemoryRecall {
        fact_ids: Vec<String>,
    },
    TelemetrySubmit {
        partition: String,
        seq: String,
        at_ns: String,
        value: String,
    },
    TelemetryReceipt {
        partition: String,
    },
}
impl MemoryRequest {
    pub fn may_commit(&self) -> bool {
        !matches!(
            self,
            Self::MemoryRecall { .. } | Self::TelemetryReceipt { .. }
        )
    }
}
fn num<T: std::str::FromStr>(s: &str) -> Result<T> {
    s.parse()
        .map_err(|_| invalid("integer", "invalid integer string"))
}
fn interval(s: &str, e: Option<&str>) -> Result<ValidInterval> {
    ValidInterval::new(
        TimestampNs(num(s)?),
        e.map(num).transpose()?.map(TimestampNs),
    )
}
fn slot(s: &str, p: &str) -> Result<MemorySlot> {
    Ok(MemorySlot {
        subject: wire::node(s)?,
        predicate: wire::pred(p)?,
    })
}
fn encoded(s: &str) -> Result<EncodedValue> {
    if s.is_empty()
        || s.len() > 34
        || !s.len().is_multiple_of(2)
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(invalid("value_hex", "invalid encoded scalar"));
    }
    let bytes = (0..s.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| invalid("value_hex", "invalid hex"))
        })
        .collect::<Result<Vec<_>>>()?;
    let v = EncodedValue::from_bytes(&bytes).map_err(|e| invalid("value_hex", e.to_string()))?;
    if matches!(
        v.decode(None)
            .map_err(|e| invalid("value_hex", e.to_string()))?,
        ontobase_id::Value::DictRef(_)
    ) {
        return Err(invalid(
            "value_hex",
            "dictionary handles cannot be supplied by clients",
        ));
    }
    Ok(v)
}
fn receipt(r: ActionReceipt) -> Value {
    use base64::Engine;
    json!({"commit":r.commit.0.to_string(),"output":base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r.output)})
}
fn recalled(row: RankedMemory) -> Value {
    let facts = |id: FactId| format!("{:016x}", u64::from_be_bytes(id.to_be_bytes()));
    let tier = match row.tier {
        MemoryTier::Episodic { model_id } => json!({"type":"episodic","model_id":model_id}),
        MemoryTier::Semantic => json!({"type":"semantic"}),
        MemoryTier::Procedural {
            template_version,
            catalog_object,
        } => {
            json!({"type":"procedural","version":template_version.to_string(),"catalog_object":catalog_object.as_ref()})
        }
    };
    use std::fmt::Write as _;
    let mut value = String::new();
    for b in row.fact.object.as_bytes() {
        let _ = write!(value, "{b:02x}");
    }
    let proofs: Vec<_> = row
        .proofs
        .into_iter()
        .map(|proof| {
            json!({
                "passage":wire::node_hex(proof.source.passage),"body":facts(proof.source.body),
                "evidence":proof.evidence.into_iter().map(facts).collect::<Vec<_>>()
            })
        })
        .collect();
    json!({"fact_id":facts(row.fact.handle.id),"subject":wire::node_hex(row.fact.subject),
           "predicate":format!("{:08x}",row.fact.predicate.get()),"value_hex":value,
           "valid_start_ns":row.fact.valid.start().0.to_string(),
           "valid_end_ns":row.fact.valid.end().map(|t|t.0.to_string()),
           "weight":row.weight,"policy_version":row.policy_version.to_string(),"tier":tier,
           "trust":format!("{:?}",row.fact.handle.trust),"proofs":proofs})
}
fn roots(rows: Vec<EpisodeRoot>) -> Result<Vec<ExtractionSupport>> {
    if rows.is_empty() || rows.len() > 1024 {
        return Err(invalid(
            "memory sources",
            "expected 1..=1024 authorized sources",
        ));
    }
    rows.into_iter()
        .map(|r| {
            if r.evidence.len() > 1024 {
                return Err(invalid("memory witnesses", "exceeds budget"));
            }
            Ok(ExtractionSupport {
                source: ExtractionSource {
                    passage: wire::node(&r.passage)?,
                    body: wire::fact_id(&r.body)?,
                },
                evidence: r
                    .evidence
                    .iter()
                    .map(|id| wire::fact_id(id))
                    .collect::<Result<_>>()?,
            })
        })
        .collect()
}
#[derive(PartialOrd, Ord, PartialEq, Eq, Clone)]
struct Scope {
    branch: (TenantId, Arc<str>),
    generation: u64,
    schema: u64,
    principal: Arc<str>,
    namespace: Arc<str>,
    tags: PolicyTagSet,
}
impl Scope {
    fn new(ctx: &AuthContext, v: &BranchVersion) -> Self {
        Self {
            branch: (v.branch.tenant, v.branch.name.clone()),
            generation: v.generation,
            schema: v.schema.0,
            principal: ctx.principal.clone(),
            namespace: ctx.namespace.clone(),
            tags: ctx.policy_tags.clone(),
        }
    }
}
struct Partition {
    scope: Scope,
    slot: MemorySlot,
    stream: tokio::sync::Mutex<MemoryStream>,
}
#[derive(Default)]
pub struct MemoryOperations {
    binding: tokio::sync::Mutex<()>,
    jobs: RwLock<BTreeMap<(Scope, String), Arc<Partition>>>,
    grants: RwLock<BTreeSet<Scope>>,
}
impl MemoryOperations {
    pub async fn allow_public_writes(
        &self,
        host: &OntoBase,
        ctx: &AuthContext,
        control: &ActionControl,
    ) -> Result<()> {
        control.check()?;
        let v = host.catalog().branch_version(&ctx.snapshot.branch).await?;
        let mut grants = self.grants.write().map_err(|_| Error::Fenced)?;
        let scope = Scope::new(ctx, &v);
        if grants.len() >= 256 && !grants.contains(&scope) {
            return Err(invalid("memory grants", "host limit reached"));
        }
        grants.insert(scope);
        Ok(())
    }
    pub async fn bind_local(
        &self,
        host: &OntoBase,
        ctx: &AuthContext,
        raw_directory: &Path,
        config: LocalStreamConfig,
        control: &ActionControl,
    ) -> Result<()> {
        if config.partition.is_empty() || config.partition.len() > 256 {
            return Err(invalid("partition", "invalid name length"));
        }
        let s = slot(&config.subject, &config.predicate)?;
        let _serial = self.binding.lock().await;
        let v = host.catalog().branch_version(&ctx.snapshot.branch).await?;
        let scope = Scope::new(ctx, &v);
        let key = (scope.clone(), config.partition.clone());
        {
            let jobs = self.jobs.read().map_err(|_| Error::Fenced)?;
            if jobs.contains_key(&key) || jobs.len() >= 256 {
                return Err(invalid("partition", "duplicate or host limit reached"));
            }
        }
        let bridge = BridgeConfig {
            low: config.low,
            high: config.high,
            window_ns: config.window_ns,
            enter_ns: config.enter_ns,
            recover_ns: config.recover_ns,
            sample_period_ns: config.sample_period_ns,
            max_sample_gap: config.max_sample_gap,
            max_window_samples: config.max_window_samples,
            checkpoint_every: config.checkpoint_every,
        };
        let binding = StreamBinding {
            source: config.partition.clone().into(),
            unit: config.unit.into(),
            version: config.version,
            slot: s,
            on: encoded(&config.on_hex)?,
            namespace: ctx.namespace.clone(),
            policy_tags: ctx.policy_tags.clone().into(),
            trust: TrustTier::ExternalUntrusted,
            origin: None,
        };
        let mut stream = MemoryStream::open(
            host.clone(),
            ctx.clone(),
            binding,
            bridge,
            Arc::new(spool::LocalInput::new(
                raw_directory,
                host.clone(),
                v.clone(),
            )),
            control,
        )
        .await?;
        // Recover raw samples whose local acknowledgement was interrupted.
        while stream.replay(256, control).await? == 256 {
            control.check()?;
        }
        let mut jobs = self.jobs.write().map_err(|_| Error::Fenced)?;
        jobs.insert(
            key,
            Arc::new(Partition {
                scope,
                slot: s,
                stream: stream.into(),
            }),
        );
        Ok(())
    }
    pub async fn run_public(
        &self,
        host: &OntoBase,
        ctx: &AuthContext,
        request: MemoryRequest,
        control: &ActionControl,
    ) -> Result<Value> {
        control.check()?;
        if request.may_commit() {
            let v = host.catalog().branch_version(&ctx.snapshot.branch).await?;
            if !self
                .grants
                .read()
                .map_err(|_| Error::Fenced)?
                .contains(&Scope::new(ctx, &v))
            {
                return Err(Error::PermissionDenied);
            }
        }
        self.run(host, ctx, request, control).await
    }
    pub async fn run(
        &self,
        host: &OntoBase,
        ctx: &AuthContext,
        request: MemoryRequest,
        control: &ActionControl,
    ) -> Result<Value> {
        control.check()?;
        let v = host.catalog().branch_version(&ctx.snapshot.branch).await?;
        let tags = Arc::new(ctx.policy_tags.clone());
        Ok(match request {
            MemoryRequest::SlotTransition {
                subject,
                predicate,
                at_ns,
                value_hex,
                key,
            } => receipt(
                host.transition_memory(
                    ctx,
                    &SlotCommand {
                        generation: v.generation,
                        schema: v.schema,
                        key: key.into(),
                        slot: slot(&subject, &predicate)?,
                        at: TimestampNs(num(&at_ns)?),
                        value: value_hex.as_deref().map(encoded).transpose()?,
                        trust: TrustTier::ExternalUntrusted,
                        policy_tags: tags,
                        origins: Vec::new(),
                    },
                    control.clone(),
                )
                .await?,
            ),
            MemoryRequest::EpisodeAppend {
                session,
                event,
                start_ns,
                end_ns,
                predicate,
                model_id,
                text,
                links,
            } => {
                if links.len() > 1024 {
                    return Err(invalid("episode links", "exceeds budget"));
                }
                let links = links
                    .into_iter()
                    .map(|l| {
                        Ok(EpisodeLink {
                            entity: wire::node(&l.entity)?,
                            predicate: wire::pred(&l.predicate)?,
                            witness: wire::fact_id(&l.witness)?,
                        })
                    })
                    .collect::<Result<_>>()?;
                receipt(
                    host.append_episode(
                        ctx,
                        &Episode {
                            generation: v.generation,
                            schema: v.schema,
                            session: session.into(),
                            event: event.into(),
                            valid: interval(&start_ns, end_ns.as_deref())?,
                            body_predicate: wire::pred(&predicate)?,
                            model_id,
                            text: text.into(),
                            links,
                            policy_tags: tags,
                        },
                        control.clone(),
                    )
                    .await?,
                )
            }
            MemoryRequest::EpisodeEnd {
                passage,
                body,
                end_ns,
                key,
            } => receipt(
                host.end_episode(
                    ctx,
                    ExtractionSource {
                        passage: wire::node(&passage)?,
                        body: wire::fact_id(&body)?,
                    },
                    end_ns.as_deref().map(num).transpose()?.map(TimestampNs),
                    &key,
                    control.clone(),
                )
                .await?,
            ),
            MemoryRequest::MemoryConsolidate {
                subject,
                class,
                predicate,
                version,
                key,
                document,
                start_ns,
                end_ns,
                sources,
                catalog_template,
            } => {
                let NodeId::Concept(class) = wire::node(&class)? else {
                    return Err(invalid("class", "expected concept ID"));
                };
                let tier =
                    catalog_template.map_or(MemoryTier::Semantic, |name| MemoryTier::Procedural {
                        template_version: version,
                        catalog_object: name.into(),
                    });
                let document = serde_json::to_vec(&document)
                    .map_err(|e| invalid("document", e.to_string()))?;
                receipt(
                    host.consolidate_memory(
                        ctx,
                        &Consolidation {
                            generation: v.generation,
                            schema: v.schema,
                            source_epoch: ctx.snapshot.commit,
                            key: key.into(),
                            version,
                            tier,
                            subject: wire::node(&subject)?,
                            class,
                            predicate: wire::pred(&predicate)?,
                            document: document.into(),
                            valid: interval(&start_ns, end_ns.as_deref())?,
                            policy_tags: tags,
                            origins: roots(sources)?,
                        },
                        control.clone(),
                    )
                    .await?,
                )
            }
            MemoryRequest::MemoryRecall { fact_ids } => {
                if fact_ids.len() > 1024 {
                    return Err(invalid("fact ids", "exceeds budget"));
                }
                let ids = fact_ids
                    .iter()
                    .map(|s| wire::fact_id(s))
                    .collect::<Result<Vec<_>>>()?;
                let policy = MemoryRanking {
                    version: 1,
                    decay: DecayPolicy::new(0.6, 0.1, 4, 86400.)?,
                    cold_below: 0.1,
                };
                let rows = host.recall_memory(ctx, &ids, policy).await?;
                Value::Array(rows.into_iter().map(recalled).collect())
            }
            req => {
                let name = match &req {
                    MemoryRequest::TelemetrySubmit { partition, .. }
                    | MemoryRequest::TelemetryReceipt { partition } => partition,
                    _ => return Err(invalid("memory operation", "unknown operation")),
                };
                let scope = Scope::new(ctx, &v);
                let p = self
                    .jobs
                    .read()
                    .map_err(|_| Error::Fenced)?
                    .get(&(scope.clone(), name.clone()))
                    .cloned()
                    .ok_or(Error::Unsupported {
                        operation: "host-bound telemetry partition",
                    })?;
                if p.scope != scope {
                    return Err(Error::PermissionDenied);
                }
                host.security().authorize_memory_slot(ctx, p.slot).await?;
                let mut stream = p.stream.lock().await;
                let current = host.catalog().branch_version(&ctx.snapshot.branch).await?;
                if current.head != ctx.snapshot.commit {
                    return Err(Error::Conflict {
                        expected: ctx.snapshot.commit,
                        actual: current.head,
                    });
                }
                if current.schema != v.schema || current.generation != v.generation {
                    return Err(Error::Fenced);
                }
                let outcome = if let MemoryRequest::TelemetrySubmit {
                    seq, at_ns, value, ..
                } = req
                {
                    let s = Sample {
                        seq: num(&seq)?,
                        at: TimestampNs(num(&at_ns)?),
                        value: num(&value)?,
                        restart_window: false,
                    };
                    match stream.process(s, control).await? {
                        SampleOutcome::Buffered => json!({"kind":"buffered"}),
                        SampleOutcome::Duplicate => json!({"kind":"duplicate"}),
                        SampleOutcome::Checkpoint => json!({"kind":"checkpoint"}),
                        SampleOutcome::Published(t, r) => {
                            json!({"kind":match t{Transition::Enter=>"enter",Transition::Recover=>"recover"},"receipt":receipt(r)})
                        }
                    }
                } else {
                    Value::Null
                };
                json!({"outcome":outcome,"processed":stream.processed_sequence().map(|v|v.to_string()),"confirmed":stream.confirmed_sequence().map(|v|v.to_string())})
            }
        })
    }
}
