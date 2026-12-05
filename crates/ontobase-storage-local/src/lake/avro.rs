//! The uncompressed Avro OCF subset required by Iceberg manifest lists and manifests.
use super::WireResult as Result;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub fn field(name: &str, id: i32, ty: Value) -> Value {
    let mut f = json!({"name":name, "field-id":id, "type":ty});
    if ty.is_array() {
        f["default"] = Value::Null;
    }
    f
}

pub fn record(name: &str, fields: Vec<Value>) -> Value {
    json!({"type":"record", "name":name, "fields":fields})
}

fn long(buf: &mut Vec<u8>, n: i64) {
    let mut u = (n as u64) << 1 ^ (n >> 63) as u64;
    while u >= 128 {
        buf.push((u as u8 & 0x7f) | 0x80);
        u >>= 7;
    }
    buf.push(u as u8);
}

fn bytes(buf: &mut Vec<u8>, data: &[u8]) -> Result<()> {
    long(buf, data.len().try_into()?);
    buf.extend_from_slice(data);
    Ok(())
}

fn encode(buf: &mut Vec<u8>, schema: &Value, value: &Value) -> Result<()> {
    if schema.is_array() {
        if schema != &json!(["null", "long"]) {
            return Err("unexpected Avro union".into());
        }
        long(buf, i64::from(!value.is_null()));
        if !value.is_null() {
            long(buf, value.as_i64().ok_or("expected optional long")?);
        }
    } else if let Some(fields) = schema["fields"].as_array() {
        for f in fields {
            let key = f["name"].as_str().ok_or("field name")?;
            encode(
                buf,
                &f["type"],
                value.get(key).ok_or("record field missing")?,
            )?;
        }
    } else {
        match schema.as_str() {
            Some("int" | "long") => long(buf, value.as_i64().ok_or("expected integer")?),
            Some("string") => bytes(buf, value.as_str().ok_or("expected string")?.as_bytes())?,
            _ => return Err("unsupported Avro manifest field".into()),
        }
    }
    Ok(())
}

pub fn write(schema: &Value, properties: &Value, rows: &[Value], marker: u128) -> Result<Vec<u8>> {
    let mut metadata = BTreeMap::from([
        ("avro.schema".to_owned(), serde_json::to_string(schema)?),
        ("avro.codec".to_owned(), "null".to_owned()),
    ]);
    for (k, v) in properties.as_object().ok_or("header map")? {
        metadata.insert(k.clone(), v.as_str().ok_or("header string")?.to_owned());
    }
    let mut buf = b"Obj\x01".to_vec();
    long(&mut buf, metadata.len().try_into()?);
    for (k, v) in metadata {
        bytes(&mut buf, k.as_bytes())?;
        bytes(&mut buf, v.as_bytes())?;
    }
    long(&mut buf, 0);
    buf.extend_from_slice(&marker.to_be_bytes());
    let mut records = Vec::new();
    for row in rows {
        encode(&mut records, schema, row)?;
    }
    if !rows.is_empty() {
        long(&mut buf, rows.len().try_into()?);
        bytes(&mut buf, &records)?;
        buf.extend_from_slice(&marker.to_be_bytes());
    }
    Ok(buf)
}

pub fn manifest_schema() -> Value {
    let data = record(
        "r2",
        vec![
            field("content", 134, json!("int")),
            field("file_path", 100, json!("string")),
            field("file_format", 101, json!("string")),
            field("partition", 102, record("r102", vec![])),
            field("record_count", 103, json!("long")),
            field("file_size_in_bytes", 104, json!("long")),
            field("first_row_id", 142, json!(["null", "long"])),
        ],
    );
    record(
        "manifest_entry",
        vec![
            field("status", 0, json!("int")),
            field("snapshot_id", 1, json!(["null", "long"])),
            field("sequence_number", 3, json!(["null", "long"])),
            field("file_sequence_number", 4, json!(["null", "long"])),
            field("data_file", 2, data),
        ],
    )
}

pub fn list_schema() -> Value {
    record(
        "manifest_file",
        vec![
            field("manifest_path", 500, json!("string")),
            field("manifest_length", 501, json!("long")),
            field("partition_spec_id", 502, json!("int")),
            field("content", 517, json!("int")),
            field("sequence_number", 515, json!("long")),
            field("min_sequence_number", 516, json!("long")),
            field("added_snapshot_id", 503, json!("long")),
            field("added_files_count", 504, json!("int")),
            field("existing_files_count", 505, json!("int")),
            field("deleted_files_count", 506, json!("int")),
            field("added_rows_count", 512, json!("long")),
            field("existing_rows_count", 513, json!("long")),
            field("deleted_rows_count", 514, json!("long")),
            field("first_row_id", 520, json!(["null", "long"])),
        ],
    )
}
