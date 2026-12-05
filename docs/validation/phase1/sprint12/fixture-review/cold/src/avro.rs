//! Null-codec Avro OCF for the two fixed Iceberg schemas in this probe.
//! Only int/long, string, [null,long] and records are needed.
use super::{Result, new_file};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::Path;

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
        assert_eq!(schema, &json!(["null", "long"]));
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
            _ => return Err("outside fixture schema".into()),
        }
    }
    Ok(())
}

pub fn write(
    path: &Path,
    schema: &Value,
    properties: &Value,
    rows: &[Value],
    marker: u128,
) -> Result<()> {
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
    long(&mut buf, rows.len().try_into()?);
    bytes(&mut buf, &records)?;
    buf.extend_from_slice(&marker.to_be_bytes());
    let mut file = new_file(path)?;
    file.write_all(&buf)?;
    file.sync_all()?;
    Ok(())
}

fn number(c: &mut Cursor<&[u8]>) -> Result<i64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let mut b = [0];
        c.read_exact(&mut b)?;
        if shift == 63 && b[0] > 1 {
            return Err("Avro long overflow".into());
        }
        v |= u64::from(b[0] & 127) << shift;
        if b[0] < 128 {
            return Ok((v >> 1) as i64 ^ -((v & 1) as i64));
        }
    }
    Err("Avro long overflow".into())
}

fn chunk<'a>(c: &mut Cursor<&'a [u8]>, n: usize) -> Result<&'a [u8]> {
    let start: usize = c.position().try_into()?;
    let end = start.checked_add(n).ok_or("length overflow")?;
    let slice = c.get_ref().get(start..end).ok_or("truncated Avro file")?;
    c.set_position(end.try_into()?);
    Ok(slice)
}

fn length_chunk<'a>(c: &mut Cursor<&'a [u8]>) -> Result<&'a [u8]> {
    let n = number(c)?.try_into()?;
    chunk(c, n)
}

fn decode(c: &mut Cursor<&[u8]>, schema: &Value) -> Result<Value> {
    if schema.is_array() {
        return match number(c)? {
            0 => Ok(Value::Null),
            1 => Ok(json!(number(c)?)),
            _ => Err("invalid union branch".into()),
        };
    }
    if let Some(fields) = schema["fields"].as_array() {
        let mut row = json!({});
        for f in fields {
            row[f["name"].as_str().ok_or("field name")?] = decode(c, &f["type"])?;
        }
        return Ok(row);
    }
    match schema.as_str() {
        Some("int" | "long") => Ok(json!(number(c)?)),
        Some("string") => Ok(json!(std::str::from_utf8(length_chunk(c)?)?)),
        _ => Err("outside fixture schema".into()),
    }
}

pub fn read(path: &Path, expected_schema: &Value) -> Result<Vec<Value>> {
    let file = fs::read(path)?;
    let mut c = Cursor::new(file.as_slice());
    assert_eq!(chunk(&mut c, 4)?, b"Obj\x01");
    let mut props = BTreeMap::new();
    let n = number(&mut c)?;
    for _ in 0..n {
        let k = length_chunk(&mut c)?;
        let v = length_chunk(&mut c)?;
        props.insert(std::str::from_utf8(k)?, v);
    }
    assert_eq!(number(&mut c)?, 0);
    assert_eq!(props["avro.codec"], b"null");
    assert_eq!(
        &serde_json::from_slice::<Value>(props["avro.schema"])?,
        expected_schema
    );
    let sync = chunk(&mut c, 16)?;
    let count = number(&mut c)?;
    assert!((1..=2).contains(&count));
    let mut block = Cursor::new(length_chunk(&mut c)?);
    let rows = (0..count)
        .map(|_| decode(&mut block, expected_schema))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(block.position(), block.get_ref().len() as u64);
    assert_eq!(chunk(&mut c, 16)?, sync);
    assert_eq!(c.position(), file.len() as u64);
    Ok(rows)
}
