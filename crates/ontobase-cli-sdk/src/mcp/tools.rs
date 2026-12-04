use super::{
    schema::{items, string},
    *,
};
use crate::wire::{node, node_hex, pred};
use base64::{Engine, engine::general_purpose::STANDARD};
use ontobase_metamodel::{AnchorKind, Datatype};
use ontobase_query::retrieval::{RetrievalRequest, TOKENIZER};
use ontobase_runtime::grounding::{GroundQuery, GroundSlot, ground_entities_with_slots};
use serde_json::{Map, json};
use std::collections::BTreeSet;

pub(super) fn evidence(id: FactId, kind: FactKind, trust: TrustTier) -> Value {
    json!({"fact_id":node_hex(NodeId::Fact(id)),"kind":if kind==FactKind::Stated{"Stated"}else{"Inferred"},"trust":match trust{TrustTier::ExternalUntrusted=>"external_untrusted",TrustTier::UserDirect=>"user_direct",TrustTier::SystemVerified=>"system_verified"}})
}
pub(super) async fn ground(
    host: &OntoBase,
    ctx: &mut ActionContext<'_>,
    id: &str,
    args: &Value,
) -> Result<Value> {
    let query = &args["query"];
    let concepts: Vec<_> = args["concepts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| {
            let n = node(
                v.as_str()
                    .ok_or_else(|| invalid("concept", "expected ID"))?,
            )?;
            match n {
                NodeId::Concept(_) => Ok(u64::from_be_bytes(n.to_be_bytes())),
                _ => Err(invalid("concept", "expected ConceptId")),
            }
        })
        .collect::<Result<_>>()?;
    let dense = query
        .get("dense")
        .map(|d| -> Result<_> {
            Ok((
                pred(string(d, "predicate")?)?,
                string(d, "model_id")?.to_owned(),
                coordinates(items(d, "values")?)?,
            ))
        })
        .transpose()?;
    let slots = query["slots"]
        .as_array()
        .into_iter()
        .flatten()
        .map(parse_slot)
        .collect::<Result<Vec<_>>>()?;
    let k = args["top_k"]
        .as_u64()
        .ok_or_else(|| invalid("top_k", "expected integer"))? as usize;
    let query = GroundQuery {
        text: query["text"].as_str().map(str::to_owned),
        dense,
    };
    let hits=ground_entities_with_slots(host,ctx,&query,&slots,&concepts,k).await?.into_iter().map(|h|json!({"entity":node_hex(h.entity),"score":h.score,"concepts":h.concepts.into_iter().map(|n|format!("{n:016x}")).collect::<Vec<_>>(),"evidence":h.evidence.iter().map(|f|evidence(f.id,f.kind,f.trust)).collect::<Vec<_>>()})).collect::<Vec<_>>();
    Ok(json!({"context_id":id,"commit":ctx.context().snapshot.commit.0.to_string(),"hits":hits}))
}

fn coordinates(values: &[Value]) -> Result<Vec<f32>> {
    values
        .iter()
        .map(|value| {
            let number = value
                .as_f64()
                .ok_or_else(|| invalid("vector", "expected a number"))?
                as f32;
            if number.is_finite() {
                Ok(number)
            } else {
                Err(invalid("vector", "coordinate outside finite f32 range"))
            }
        })
        .collect()
}

fn parse_slot(slot: &Value) -> Result<GroundSlot> {
    use media_v2::FieldValue;
    let value = match string(slot, "modality")? {
        "dense" => FieldValue::Dense(coordinates(items(slot, "values")?)?.into()),
        "multi_vector" => {
            let tokens = items(slot, "tokens")?
                .iter()
                .map(|row| {
                    let values = row
                        .as_array()
                        .ok_or_else(|| invalid("tokens", "expected a coordinate array"))?;
                    coordinates(values).map(Into::into)
                })
                .collect::<Result<Vec<_>>>()?;
            FieldValue::MultiVector(tokens.into())
        }
        "binary" => {
            let bytes = STANDARD
                .decode(string(slot, "bytes_base64")?)
                .map_err(|_| invalid("binary", "invalid base64 words"))?;
            FieldValue::Binary(bytes.into())
        }
        _ => return Err(invalid("modality", "unknown vector query modality")),
    };
    Ok(GroundSlot {
        predicate: pred(string(slot, "predicate")?)?,
        model: string(slot, "model_id")?.into(),
        value,
    })
}

pub(super) async fn expand(ctx: &mut ActionContext<'_>, id: &str, args: &Value) -> Result<Value> {
    let model = ctx.model();
    let mut request = RetrievalRequest::default();
    for seed in items(args, "seeds")? {
        request.seeds.push((
            node(string(seed, "id")?)?,
            seed["weight"]
                .as_f64()
                .ok_or_else(|| invalid("weight", "expected number"))?,
        ));
    }
    request
        .seed_evidence_predicates
        .push(PredId::new(model.abox.type_predicate));
    for (&p, property) in &model.tbox.predicates {
        let pred = PredId::new(p);
        if p != model.abox.type_predicate && property.datatype == Datatype::Node {
            request.edge_predicates.push(pred);
            request.ontology_predicates.push(pred);
        }
    }
    request.passage_predicates = model
        .anchors
        .iter()
        .filter(|a| matches!(a.kind, AnchorKind::FullText))
        .map(|a| PredId::new(a.predicate))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let graph = ctx.retrieve(&request).await?;
    let ranking = graph.ppr(Default::default())?;
    let tree = graph.pcst_wire(
        node(string(args, "root")?)?,
        &ranking,
        args["budget_tokens"]
            .as_u64()
            .ok_or_else(|| invalid("budget_tokens", "expected integer"))? as usize,
        args["include_proofs"].as_bool().unwrap_or(true),
    )?;
    Ok(
        json!({"context_id":id,"status":format!("{:?}",tree.status),"tokens":tree.tokens,"tokenizer":TOKENIZER,"context_ndjson":tree.text}),
    )
}

pub(super) async fn invoke(
    host: &OntoBase,
    state: &mut Decision,
    args: &Value,
    cancel: &CallCancel,
) -> Result<Value> {
    let name = string(args, "action")?;
    let key = string(args, "idempotency_key")?;
    let action = state
        .ctx
        .model()
        .actions
        .iter()
        .find(|a| a.name == name)
        .ok_or(Error::PermissionDenied)?;
    let wire = action
        .wire
        .as_ref()
        .filter(|_| action.module_digest.is_some())
        .ok_or(Error::Unsupported {
            operation: "catalog wire binding",
        })?;
    let params = args["args"]
        .as_object()
        .ok_or_else(|| invalid("args", "expected object"))?;
    if wire.fields.len() != params.len() {
        return Err(invalid("args", "fields do not match pinned action"));
    }
    let mut input = node(string(args, "focus")?)?.to_be_bytes().to_vec();
    for field in &wire.fields {
        let raw = params
            .get(&field.name)
            .ok_or_else(|| invalid("args", "missing declared field"))?;
        // Ordinary JSON scalars are interpreted exclusively by the pinned catalog.
        if field.datatype == Datatype::Utf8 {
            let text = raw
                .as_str()
                .ok_or_else(|| invalid("args", "expected UTF-8"))?;
            let len = u32::try_from(text.len()).map_err(|_| invalid("args", "text too long"))?;
            input.extend(len.to_be_bytes());
            input.extend(text.as_bytes());
        } else {
            let tag = match field.datatype {
                Datatype::Node => "node",
                Datatype::Int64 => "i64",
                Datatype::TimestampNs => "timestamp_ns",
                Datatype::Bool => "bool",
                Datatype::Float64 => "f64",
                Datatype::Decimal128 { .. } => "decimal",
                Datatype::Utf8 => return Err(invalid("args", "unexpected text binding")),
            };
            let tagged = Value::Object(Map::from_iter([(tag.to_string(), raw.clone())]));
            let value = crate::wire::decode_value(
                &tagged,
                &field.datatype,
                host.storage(),
                &state.ctx.context().snapshot.branch,
                crate::wire::TextMode::Read,
            )
            .await?;
            input.extend(value.as_bytes());
        }
        if input.len() > 65536 {
            return Err(invalid("args", "encoded arguments exceed budget"));
        }
    }
    let mut hash = blake3::Hasher::new();
    hash.update(&(name.len() as u64).to_be_bytes());
    hash.update(name.as_bytes());
    hash.update(&input);
    let hash = *hash.finalize().as_bytes();
    match &state.dispatch {
        Some((k, h)) if k != key || h != &hash => return Err(Error::IdempotencyConflict),
        _ => {}
    }
    cancel.control.check()?;
    state.dispatch = Some((key.to_owned(), hash));
    let result = if args["approval_ticket"].as_bool() == Some(true) {
        state
            .ctx
            .invoke_with_ticket(
                name.into(),
                key.into(),
                input.into(),
                cancel.control.clone(),
            )
            .await?
    } else {
        state
            .ctx
            .invoke_controlled(
                name.into(),
                key.into(),
                input.into(),
                cancel.control.clone(),
            )
            .await?
    };
    match result {
        ActionOutcome::Completed(receipt) => {
            Ok(json!({"status":"completed","receipt_b64":STANDARD.encode(&receipt)}))
        }
        ActionOutcome::ApprovalRequired => Ok(json!({"status":"hitl_approval_required"})),
        ActionOutcome::ApprovalPending(ticket) => {
            let impact = match ticket.impact {
                ApprovalImpact::NotSimulated => json!("not_simulated"),
                ApprovalImpact::Simulated {
                    additions,
                    withdrawals,
                    conflicts_added,
                    conflicts_removed,
                } => {
                    json!({"additions":additions,"withdrawals":withdrawals,"conflicts_added":conflicts_added,"conflicts_removed":conflicts_removed})
                }
                _ => {
                    return Err(Error::Unsupported {
                        operation: "approval impact",
                    });
                }
            };
            Ok(json!({"status":"hitl_approval_required", "ticket":{
                "id":ticket.id.as_ref(), "impact":impact, "branch":ticket.snapshot.branch.name.as_ref(),
                "branch_identity":ticket.branch_identity.to_string(), "commit":ticket.snapshot.commit.0.to_string(),
                "schema":ticket.schema.0.to_string(), "valid_at_ns":ticket.snapshot.valid_at.ok_or(Error::PermissionDenied)?.0.to_string()
            }}))
        }
        _ => Err(Error::Unsupported {
            operation: "action outcome",
        }),
    }
}
