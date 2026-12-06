use super::{schema, *};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use std::fmt;

struct Unique(Value);
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        d.deserialize_any(JsonVisitor)
    }
}
struct JsonVisitor;
impl<'de> Visitor<'de> for JsonVisitor {
    type Value = Unique;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("bounded JSON with distinct object keys")
    }
    fn visit_unit<E: de::Error>(self) -> std::result::Result<Unique, E> {
        Ok(Unique(Value::Null))
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> std::result::Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<Unique, E> {
        Ok(Unique(
            serde_json::Number::from_f64(v)
                .ok_or_else(|| E::custom("nonfinite number"))?
                .into(),
        ))
    }
    fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Unique, A::Error> {
        let mut values = Vec::new();
        while let Some(Unique(v)) = seq.next_element()? {
            values.push(v);
        }
        Ok(Unique(values.into()))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Unique, A::Error> {
        let mut values = serde_json::Map::new();
        while let Some(k) = map.next_key::<String>()? {
            if values.contains_key(&k) {
                return Err(de::Error::custom("duplicate object key"));
            }
            values.insert(k, map.next_value::<Unique>()?.0);
        }
        Ok(Unique(values.into()))
    }
}
pub(super) fn parse(bytes: &[u8]) -> std::result::Result<Value, Value> {
    if bytes.len() > schema::MAX_FRAME {
        return Err(error(&Value::Null, -32600, "frame too large"));
    }
    serde_json::from_slice::<Unique>(bytes)
        .map(|v| v.0)
        .map_err(|_| error(&Value::Null, -32700, "invalid JSON"))
}
pub(super) fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
pub(super) fn request_id(msg: &Value) -> Option<String> {
    let v = msg.get("id")?;
    (v.is_i64() || v.is_u64() || v.as_str().is_some_and(|s| s.len() <= 256)).then(|| v.to_string())
}
pub(super) fn version(msg: &Value) -> Option<&str> {
    msg.pointer("/params/_meta/io.modelcontextprotocol~1protocolVersion")
        .and_then(Value::as_str)
}
pub(super) fn domain(err: Error, action: bool) -> Value {
    let mut payload = match &err {
        Error::PermissionDenied | Error::NotFound { .. } => json!({"code":"permission_denied"}),
        Error::SourceCommitted { epoch, .. } if action => {
            json!({"code":"source_committed","commit":epoch.0.to_string(),"message":"source committed; entailment pending"})
        }
        Error::InvalidInput { field, reason } => {
            json!({"code":"invalid_input","field":field,"message":reason})
        }
        Error::Unsupported { operation } => json!({"code":"unsupported","operation":operation}),
        Error::ConstraintViolations { violations } => {
            json!({"code":"shacl","violations":violations.iter().map(|v|json!({"focus_node":crate::wire::node_hex(v.focus_node),"shape_id":v.shape_id,"constraint":v.constraint,"path":v.path,"message":v.message})).collect::<Vec<_>>()})
        }
        Error::ReasoningBudget {
            resource, limit, ..
        } => json!({"code":"budget","resource":resource,"limit":limit}),
        Error::Conflict { .. } => json!({"code":"conflict"}),
        Error::Fenced => json!({"code":"fenced"}),
        Error::LeaseExpired => json!({"code":"lease_expired"}),
        Error::IdempotencyConflict => json!({"code":"idempotency_conflict"}),
        Error::Cancelled { .. } => json!({"code":"cancelled"}),
        Error::Timeout { .. } => json!({"code":"timeout"}),
        Error::NotEntailed { .. } => json!({"code":"not_entailed"}),
        _ => json!({"code":"backend_error"}),
    };
    if payload.to_string().len() > schema::MAX_FRAME / 2 {
        payload = json!({"code":"response_budget"});
    }
    json!({"resultType":"complete","isError":true,"content":[{"type":"text","text":payload.to_string()}]})
}
pub(super) fn metadata_error(msg: &Value) -> Option<Value> {
    let id = &msg["id"];
    if msg["jsonrpc"] != "2.0" || request_id(msg).is_none() || msg["method"].as_str().is_none() {
        return Some(error(&Value::Null, -32600, "invalid request"));
    }
    let Some(version) = version(msg) else {
        return Some(error(id, -32602, "missing protocol version"));
    };
    if version != VERSION {
        return Some(
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32022,"message":"unsupported protocol version","data":{"supported":[VERSION],"requested":version}}}),
        );
    }
    let meta = &msg["params"]["_meta"];
    if meta
        .get("io.modelcontextprotocol/clientInfo")
        .is_some_and(|v| v["name"].as_str().is_none() || v["version"].as_str().is_none())
        || !meta["io.modelcontextprotocol/clientCapabilities"].is_object()
    {
        return Some(error(id, -32602, "invalid request metadata"));
    }
    None
}
/// Keep the complete protocol state machine out of each transport's task frame.
/// In debug MSVC builds, moving a large inline worker when spawning from the CLI
/// entry thread can exhaust that thread's 1 MiB stack before reading a request.
pub(super) fn dispatch<'a>(
    service: &'a DecisionService,
    caller: &'a Caller,
    msg: &'a Value,
    cancel: &'a CallCancel,
) -> std::pin::Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
    Box::pin(handle(service, caller, msg, cancel))
}
async fn handle(
    service: &DecisionService,
    caller: &Caller,
    msg: &Value,
    cancel: &CallCancel,
) -> Value {
    let id = &msg["id"];
    if let Some(err) = metadata_error(msg) {
        return err;
    }
    let mut result = match msg["method"].as_str() {
        Some("server/discover") => {
            let mut discovery = json!({"resultType":"complete","supportedVersions":[VERSION],"capabilities":{"tools":{},"resources":{},"experimental":{"io.ontobase/extraction-v1":{"method":"ontobase/extract","requires":"context_id"}}},"_meta":{"io.modelcontextprotocol/serverInfo":{"name":"OntoBase","version":env!("CARGO_PKG_VERSION")}}});
            if service
                .archive_branch
                .as_ref()
                .is_some_and(|b| b.tenant == caller.tenant)
            {
                discovery["capabilities"]["experimental"]["io.ontobase/archive-v1"] = json!({"method":"ontobase/archive","encoding":"base64url","max_chunk_bytes":262144});
            }
            if service
                .memory
                .as_ref()
                .is_some_and(|(b, _)| b.tenant == caller.tenant)
            {
                discovery["capabilities"]["experimental"]["io.ontobase/memory-v1"] =
                    json!({"method":"ontobase/memory"});
            }
            if service
                .w3c
                .as_ref()
                .is_some_and(|s| s.db.branch().tenant == caller.tenant)
            {
                discovery["capabilities"]["experimental"]["io.ontobase/w3c-v1"] = json!({"method":"ontobase/w3c","operations":["sparql","export_rdf","read_chunk"],"decision_binding":"context_id","import":"host-issued artifact via onto_invoke_action","max_chunk_bytes":262144});
            }
            discovery
        }
        Some("ontobase/w3c") => {
            let Some(access) = service
                .w3c
                .as_ref()
                .filter(|s| s.db.branch().tenant == caller.tenant)
            else {
                return error(id, -32601, "unavailable method");
            };
            let Ok(params) = serde_json::from_value(msg["params"].clone()) else {
                return error(id, -32602, "invalid W3C request");
            };
            if !Arc::ptr_eq(&service.host, &access.db.host()) {
                return error(id, -32002, "unavailable handle");
            }
            match Box::pin(service.w3c_result(caller, params, cancel)).await {
                Ok(v) => json!({"resultType":"complete","structuredContent":v}),
                Err(e) => domain(e, false),
            }
        }
        Some("ontobase/memory") => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Params {
                commit: String,
                valid_at: String,
                operation: crate::memory_api::MemoryRequest,
                #[serde(rename = "_meta")]
                _meta: Value,
            }
            let Some((branch, memory)) = service
                .memory
                .as_ref()
                .filter(|(b, _)| b.tenant == caller.tenant)
            else {
                return error(id, -32601, "unavailable method");
            };
            let Ok(p) = serde_json::from_value::<Params>(msg["params"].clone()) else {
                return error(id, -32602, "invalid memory request");
            };
            let (Ok(epoch), Ok(at)) = (p.commit.parse::<u64>(), p.valid_at.parse::<i64>()) else {
                return error(id, -32602, "invalid snapshot");
            };
            let ctx = AuthContext {
                principal: caller.principal.clone(),
                namespace: caller.namespace.clone(),
                policy_tags: caller.policy_tags.clone(),
                snapshot: SnapshotView {
                    branch: branch.clone(),
                    commit: CommitEpoch(epoch),
                    valid_at: Some(TimestampNs(at)),
                },
            };
            match memory
                .run_public(&service.host, &ctx, p.operation, &cancel.write_control())
                .await
            {
                Ok(value) => json!({"resultType":"complete","structuredContent":value}),
                Err(e) => domain(e, true),
            }
        }
        Some("ontobase/archive") => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Params {
                commit: String,
                operation: crate::archive::Operation,
                #[serde(rename = "_meta")]
                _meta: Value,
            }
            let Some(branch) = service
                .archive_branch
                .as_ref()
                .filter(|b| b.tenant == caller.tenant)
            else {
                return error(id, -32601, "unavailable method");
            };
            let Ok(p) = serde_json::from_value::<Params>(msg["params"].clone()) else {
                return error(id, -32602, "invalid archive request");
            };
            let Ok(commit) = p.commit.parse::<u64>() else {
                return error(id, -32602, "invalid source commit");
            };
            let ctx = AuthContext {
                principal: caller.principal.clone(),
                namespace: caller.namespace.clone(),
                policy_tags: caller.policy_tags.clone(),
                snapshot: SnapshotView {
                    branch: branch.clone(),
                    commit: CommitEpoch(commit),
                    valid_at: None,
                },
            };
            let result = if p.operation.may_commit() {
                cancel
                    .read(service.admin_actions.issue(
                        &service.host,
                        &service.archives,
                        caller,
                        &ctx,
                        p.operation,
                    ))
                    .await
            } else {
                service
                    .archives
                    .run(&service.host, &ctx, p.operation, &cancel.write_control())
                    .await
            };
            match result {
                Ok(result) => json!({"resultType":"complete","structuredContent":result}),
                Err(e) => domain(e, true),
            }
        }
        Some("ontobase/extract") => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct ExtractParams {
                context_id: String,
                input: crate::extraction::Input,
                #[serde(rename = "_meta")]
                _metadata: Value,
            }
            let Ok(p) = serde_json::from_value::<ExtractParams>(msg["params"].clone()) else {
                return error(id, -32602, "invalid extraction envelope");
            };
            match service
                .extract(caller, &p.context_id, p.input, cancel)
                .await
            {
                Ok(content) => {
                    json!({"resultType":"complete","content":[],"structuredContent":content})
                }
                Err(e) => domain(e, true),
            }
        }
        Some("resources/list") => json!({"resources":[]}),
        Some("resources/templates/list") => {
            json!({"resourceTemplates":[{"name":"ontology-grammar","uriTemplate":"ontobase://grammar/{branch_b64}/{commit}/{valid_at_ns}/{class_id}/{dialect}","mimeType":"application/json","description":"Base64url branch name, decimal source and instant, hexadecimal ConceptId and llguidance/xgrammar/json-schema dialect"}]})
        }
        Some("resources/read") => {
            let Some(uri) = msg["params"]["uri"].as_str() else {
                return error(id, -32602, "missing resource URI");
            };
            match cancel.read(service.read_grammar(caller, uri)).await {
                Ok(resource) => {
                    json!({"contents":[{"uri":uri,"mimeType":"application/json","text":resource.to_string()}]})
                }
                Err(_) => return error(id, -32002, "resource unavailable"),
            }
        }
        Some("tools/list") => match schema::catalog() {
            Ok(v) => v.clone(),
            Err(_) => return error(id, -32603, "catalog unavailable"),
        },
        Some("tools/call") => {
            let params = &msg["params"];
            let Some(name) = params["name"].as_str() else {
                return error(id, -32602, "missing tool name");
            };
            let Ok(def) = schema::tool(name) else {
                return error(id, -32602, "unknown tool");
            };
            if schema::check(&params["arguments"], &def["inputSchema"]).is_err() {
                return error(id, -32602, "invalid tool arguments");
            }
            match service
                .call(caller, name, params["arguments"].clone(), cancel)
                .await
            {
                Ok(content) => {
                    json!({"resultType":"complete","content":[],"structuredContent":content})
                }
                Err(e) => domain(e, name == "onto_invoke_action"),
            }
        }
        _ => return error(id, -32601, "method not found"),
    };
    result["_meta"]["io.modelcontextprotocol/serverInfo"] =
        json!({"name":"OntoBase","version":env!("CARGO_PKG_VERSION")});
    json!({"jsonrpc":"2.0","id":id,"result":result})
}
