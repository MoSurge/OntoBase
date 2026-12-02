use crate::{Embedded, invalid, mcp::CallCancel, wire};
use ontobase_metamodel::Datatype;
use ontobase_traits::*;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;

/// Trusted in-process ingestion. The public MCP service has no raw write method.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputChange {
    pub op: Operation,
    pub fact_id: String,
    pub subject: String,
    pub predicate: String,
    pub object: Value,
    pub valid_start_ns: String,
    pub valid_end_ns: Option<String>,
    #[serde(default)]
    pub policy_tags: PolicyTagSet,
    #[serde(default)]
    pub external: bool,
    pub field: Option<InputField>,
}
#[derive(Copy, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Insert,
    Retract,
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InputField {
    Text {
        model_id: u32,
        body: String,
    },
    Dense {
        model_id: u32,
        values: Vec<f32>,
        bit_width: u8,
    },
}
impl Embedded {
    pub async fn write_inputs(
        &self,
        changes: Vec<InputChange>,
        namespace: &str,
        expected_head: Option<CommitEpoch>,
        cancel: &CallCancel,
    ) -> Result<CommitEpoch> {
        if changes.is_empty() || changes.len() > 65536 || namespace.is_empty() {
            return Err(invalid("batch", "invalid batch size or empty namespace"));
        }
        let _guard = self.admit_write(cancel).await?;
        let latest = self
            .host()
            .catalog()
            .read_manifest(self.branch(), None)
            .await?;
        if let Some(expected) = expected_head.filter(|e| *e != latest.commit) {
            return Err(Error::Conflict {
                expected,
                actual: latest.commit,
            });
        }
        let model = self.model_at(Some(latest.commit)).await?;
        // Encoding a long string may intern it. From here the admitted worker drains
        // through durable publication and entailment, even if the waiter cancels.
        cancel.read(async { Ok(()) }).await?;
        let host = self.host();
        let mut writes = WriteBatch::default();
        let mut media = MediaBatch::default();
        for c in changes {
            let subject = wire::node(&c.subject)?;
            let predicate = wire::pred(&c.predicate)?;
            let datatype = model
                .tbox
                .predicates
                .get(&predicate.get())
                .map(|p| p.datatype)
                .or_else(|| {
                    (predicate.get() == model.abox.type_predicate).then_some(Datatype::Node)
                })
                .ok_or_else(|| invalid("predicate", "not declared in schema"))?;
            let ns = |s: &str| {
                s.parse::<i64>()
                    .map(TimestampNs)
                    .map_err(|e| invalid("timestamp", e.to_string()))
            };
            let valid = ValidInterval::new(
                ns(&c.valid_start_ns)?,
                c.valid_end_ns.as_deref().map(ns).transpose()?,
            )?;
            let kind = match c.op {
                Operation::Insert => ChangeKind::Insert,
                Operation::Retract => ChangeKind::Retract,
            };
            let object = wire::decode_value(
                &c.object,
                &datatype,
                host.storage(),
                self.branch(),
                if kind == ChangeKind::Insert {
                    wire::TextMode::Write
                } else {
                    wire::TextMode::Read
                },
            )
            .await?;
            let fact = FactRecord {
                subject,
                predicate,
                object,
                valid,
                confidence: Confidence::ONE,
                props_ref: None,
                handle: FactHandle {
                    id: wire::fact_id(&c.fact_id)?,
                    tenant: self.branch().tenant,
                    namespace: namespace.into(),
                    kind: FactKind::Stated,
                    trust: if c.external || c.field.is_some() {
                        TrustTier::ExternalUntrusted
                    } else {
                        TrustTier::UserDirect
                    },
                    policy_tags: Arc::new(c.policy_tags),
                },
            };
            if let Some(field) = c.field {
                let (model_id, format, value) = match field {
                    InputField::Text { model_id, body } => {
                        (model_id, FieldFormat::Text, FieldValue::Text(body.into()))
                    }
                    InputField::Dense {
                        model_id,
                        values,
                        bit_width,
                    } => {
                        if values.is_empty()
                            || values.len() > 65536
                            || !(1..=4).contains(&bit_width)
                            || values.iter().any(|v| !v.is_finite())
                        {
                            return Err(invalid(
                                "vector",
                                "invalid vector dimensions, width or values",
                            ));
                        }
                        (
                            model_id,
                            FieldFormat::Dense {
                                dim: values.len() as u32,
                                bit_width,
                                metric: VectorMetric::SquaredL2,
                            },
                            FieldValue::Dense(values.into()),
                        )
                    }
                };
                media.fields.push(FieldChange {
                    fact: fact.clone(),
                    model_id,
                    format,
                    value: (kind == ChangeKind::Insert).then_some(value),
                });
            }
            writes.changes.push(FactChange { kind, fact });
        }
        self.write_admitted(writes, media, Some(latest.commit))
            .await
    }
}
