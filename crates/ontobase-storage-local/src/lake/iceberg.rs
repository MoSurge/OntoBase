//! Construct complete replacement snapshots and immutable metadata for the local v3 profile.
use super::{WireResult, avro, bloom, data, projection};
use crate::warm::shred::{FieldRegistry, WarmValue as V};
use ontobase_traits::{Bytes, LakeProjection};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) type Files = BTreeMap<String, Bytes>;
pub(super) const TABLES: [&str; 3] = ["objects_shredded", "facts_stated", "facts_inferred"];
pub(super) const PORTABLE: &str = "file:///ontobase-lake";
fn number(v: &Value) -> WireResult<i64> {
    v.as_i64().ok_or_else(|| "invalid Iceberg integer".into())
}
fn uuid(seed: &[u8], table: &str) -> String {
    let mut h = blake3::Hasher::new_derive_key("OntoBase/Iceberg/table UUID/1");
    h.update(seed);
    h.update(table.as_bytes());
    let s = h.finalize().to_hex().to_string();
    format!(
        "{}-{}-5{}-8{}-{}",
        &s[..8],
        &s[8..12],
        &s[13..16],
        &s[17..20],
        &s[20..32]
    )
}
pub(super) fn extend(files: &mut Files, p: &LakeProjection) -> WireResult<[u64; 3]> {
    let mut index = match files.get("archive.json") {
        Some(b) => serde_json::from_slice(b)?,
        None => json!({"format":1,"tables":[[],[],[]],"registry":{}}),
    };
    let registry = FieldRegistry::restore(serde_json::from_value(index["registry"].clone())?)?;
    let projection = projection::tables(p, registry)?;
    index["registry"] = serde_json::to_value(projection.registry.entries())?;
    let domain = blake3::Hash::from_bytes(p.domain).to_hex().to_string();
    index["authorization-domain"] = json!(domain);
    index["source"] = json!({"tenant":p.source.branch.tenant.0,"branch":p.source.branch.name.as_ref(),"generation":p.source.generation,"epoch":p.source.head.0,"schema":p.source.schema.0,"rules":blake3::Hash::from_bytes(p.rules).to_hex().to_string()});
    for (i, b) in projection.warm.into_iter().enumerate() {
        files.insert(format!("warm/e{}-{i}.vortex", p.source.head.0), b.into());
    }
    let mut ids = [0; 3];
    let mut seed = p.domain.to_vec();
    seed.extend(p.source.branch.tenant.0.to_be_bytes());
    seed.extend(p.source.generation.to_be_bytes());
    seed.extend(p.source.branch.name.as_bytes());
    for (i, t) in projection.tables.into_iter().enumerate() {
        p.control.check()?;
        let table = TABLES[i];
        let table_id = uuid(&seed, table);
        // Keep IDs positive signed longs including source epoch zero.
        let snap = p
            .source
            .head
            .0
            .checked_mul(3)
            .and_then(|v| v.checked_add(i as u64 + 1))
            .and_then(|v| i64::try_from(v).ok())
            .ok_or("Iceberg snapshot ID exhausted")?;
        ids[i] = snap as u64;
        let gens = index["tables"][i]
            .as_array_mut()
            .ok_or("invalid table history")?;
        let seq = i64::try_from(gens.len() + 1)?;
        let data_file = format!("{table}/data/{snap}.parquet");
        let bytes = data::parquet(&t.fields, &t.rows)?;
        let mut fields = BTreeMap::new();
        for (col, field) in t.fields.iter().enumerate() {
            let mut values = Vec::new();
            for row in &t.rows {
                let val = row.get(col).ok_or("missing Bloom field")?;
                if matches!(val, V::Null) {
                    continue;
                }
                if field.name == "_variant_overflow"
                    && let V::Object(obj) = val
                {
                    for (k, v) in obj {
                        let pred = u32::from_str_radix(
                            k.strip_prefix("p_").ok_or("invalid overflow key")?,
                            16,
                        )?;
                        let V::List(items) = v else {
                            return Err("overflow value is not a collection".into());
                        };
                        for item in items {
                            let (m, b) = data::variant(item)?;
                            let mut key = (m.len() as u64).to_be_bytes().to_vec();
                            key.extend(m);
                            key.extend(b);
                            fields
                                .entry((field.id, Some(pred)))
                                .or_insert_with(Vec::new)
                                .push(key);
                        }
                    }
                }
                if matches!(field.kind, data::Kind::List(_, _))
                    && let V::List(items) = val
                {
                    for item in items {
                        let (m, b) = data::variant(item)?;
                        let mut k = (m.len() as u64).to_be_bytes().to_vec();
                        k.extend(m);
                        k.extend(b);
                        values.push(k);
                    }
                }
                let (meta, value) = data::variant(val)?;
                let mut key = (meta.len() as u64).to_be_bytes().to_vec();
                key.extend(meta);
                key.extend(value);
                values.push(key);
            }
            if !values.is_empty() {
                fields.insert((field.id, None), values);
            }
        }
        let (puffin, blobs, footer) = bloom::build(&table_id, &domain, snap, seq, &fields)?;
        let size = bytes.len();
        let stat_len = puffin.len();
        let stat_digest = blake3::hash(&puffin).to_hex().to_string();
        let data_digest = blake3::hash(&bytes).to_hex().to_string();
        files.insert(data_file, bytes.into());
        files.insert(format!("{table}/metadata/{snap}.puffin"), puffin.into());
        let mut schema = json!({"type":"struct","fields":t.fields.iter().map(|f|f.iceberg()).collect::<Vec<_>>()});
        let mut fixed = BTreeMap::new();
        for g in gens.iter() {
            for f in g["schema"]["fields"]
                .as_array()
                .ok_or("missing historical Iceberg schema")?
            {
                fixed.insert(number(&f["id"])?, f);
            }
        }
        for f in schema["fields"]
            .as_array()
            .ok_or("missing Iceberg fields")?
        {
            if fixed.get(&number(&f["id"])?).is_some_and(|old| *old != f) {
                return Err("incompatible change to a previously issued Iceberg field ID".into());
            }
        }
        let prior = gens.last();
        let schema_id = match prior {
            Some(g) if g["schema"]["fields"] == schema["fields"] => {
                number(&g["schema"]["schema-id"])?
            }
            Some(g) => number(&g["schema"]["schema-id"])?
                .checked_add(1)
                .ok_or("schema ID exhausted")?,
            None => 0,
        };
        schema["schema-id"] = json!(schema_id);
        let first = prior
            .map(|g| {
                number(&g["first"]).and_then(|id| {
                    id.checked_add(number(&g["rows"])?)
                        .ok_or_else(|| "row ID exhausted".into())
                })
            })
            .transpose()?
            .unwrap_or(0);
        let time = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis(),
        )?;
        gens.push(json!({"id":snap,"uuid":table_id,"schema":schema,"time":time,"rows":t.rows.len(),"size":size,"first":first,"blobs":blobs,"footer":footer,"stat_size":stat_len,"stat_digest":stat_digest,"data_digest":data_digest}));
    }
    index["warm-files"] = json!(
        files
            .keys()
            .filter(|k| k.starts_with("warm/"))
            .collect::<Vec<_>>()
    );
    files.insert("archive.json".into(), serde_json::to_vec(&index)?.into());
    files.extend(render(&index, PORTABLE)?);
    Ok(ids)
}

pub(super) fn render(index: &Value, root: &str) -> WireResult<Files> {
    let mut out = Files::new();
    for (i, table) in TABLES.into_iter().enumerate() {
        let uri = format!("{root}/{table}");
        let mut snapshots = Vec::new();
        let mut schemas = BTreeMap::new();
        let mut log = Vec::new();
        let mut meta_log = Vec::new();
        let mut stats = Vec::new();
        let mut prior = None;
        let mut high = 0;
        let gens = index["tables"][i].as_array().ok_or("missing table")?;
        for (j, g) in gens.iter().enumerate() {
            let seq = j + 1;
            let snap = number(&g["id"])?;
            let n = number(&g["rows"])?;
            let first = number(&g["first"])?;
            let now = number(&g["time"])?;
            let schema = &g["schema"];
            let sid = number(&schema["schema-id"])?;
            schemas.insert(sid, schema);
            for field in schema["fields"].as_array().ok_or("Iceberg schema fields")? {
                high = high.max(number(&field["id"])?);
                if let Some(e) = field["type"]["element-id"].as_i64() {
                    high = high.max(e);
                }
            }
            let marker = |tag: &str| {
                let h = blake3::hash(format!("{table}/{snap}/{tag}").as_bytes());
                let mut id = [0; 16];
                id.copy_from_slice(&h.as_bytes()[..16]);
                u128::from_be_bytes(id)
            };
            let m_rel = format!("metadata/{snap}-m0.avro");
            let l_rel = format!("metadata/snap-{snap}.avro");
            let entry = json!({"status":1,"snapshot_id":snap,"sequence_number":null,"file_sequence_number":null,
                "data_file":{"content":0,"file_path":format!("{uri}/data/{snap}.parquet"),"file_format":"PARQUET","partition":{},"record_count":n,"file_size_in_bytes":g["size"],"first_row_id":null}});
            let m = avro::write(
                &avro::manifest_schema(),
                &json!({"schema":schema.to_string(),"schema-id":sid.to_string(),"partition-spec":"[]","partition-spec-id":"0","format-version":"3","content":"data"}),
                &[entry],
                marker("manifest"),
            )?;
            let list = json!({"manifest_path":format!("{uri}/{m_rel}"),"manifest_length":m.len(),"partition_spec_id":0,"content":0,"sequence_number":seq,"min_sequence_number":seq,
                "added_snapshot_id":snap,"added_files_count":1,"existing_files_count":0,"deleted_files_count":0,"added_rows_count":n,"existing_rows_count":0,"deleted_rows_count":0,"first_row_id":first});
            let l = avro::write(
                &avro::list_schema(),
                &json!({"snapshot-id":snap.to_string(),"sequence-number":seq.to_string(),"parent-snapshot-id":prior.unwrap_or(Value::Null).to_string(),"first-row-id":first.to_string(),"format-version":"3"}),
                &[list],
                marker("list"),
            )?;
            out.insert(format!("{table}/{m_rel}"), m.into());
            out.insert(format!("{table}/{l_rel}"), l.into());
            let mut snapshot = json!({"snapshot-id":snap,"sequence-number":seq,"timestamp-ms":now,"schema-id":sid,"manifest-list":format!("{uri}/{l_rel}"),"first-row-id":first,
                "added-rows":n,"summary":{"operation":if j==0{"append"}else{"overwrite"},"added-data-files":"1","added-records":n.to_string(),"total-data-files":"1","total-records":n.to_string()}});
            if j > 0 {
                snapshot["parent-snapshot-id"] = gens[j - 1]["id"].clone();
            }
            snapshots.push(snapshot);
            log.push(json!({"timestamp-ms":now,"snapshot-id":snap}));
            stats.push(json!({"snapshot-id":snap,"statistics-path":format!("{uri}/metadata/{snap}.puffin"),"file-size-in-bytes":g["stat_size"],"file-footer-size-in-bytes":g["footer"],"blob-metadata":g["blobs"]}));
            let meta = json!({"format-version":3,"table-uuid":g["uuid"],"location":uri,"last-sequence-number":seq,"last-updated-ms":now,"last-column-id":high,
                "current-schema-id":sid,"schemas":schemas.values().copied().collect::<Vec<_>>(),"default-spec-id":0,"partition-specs":[{"spec-id":0,"fields":[]}],"last-partition-id":999,
                "default-sort-order-id":0,"sort-orders":[{"order-id":0,"fields":[]}],"properties":{},"next-row-id":first.checked_add(n).ok_or("row ID exhausted")?,
                "current-snapshot-id":snap,"snapshots":snapshots,"snapshot-log":log,"metadata-log":meta_log,"refs":{"main":{"snapshot-id":snap,"type":"branch"}},"statistics":stats});
            let rel = format!("metadata/v{seq}.metadata.json");
            out.insert(format!("{table}/{rel}"), serde_json::to_vec(&meta)?.into());
            meta_log.push(json!({"timestamp-ms":now,"metadata-file":format!("{uri}/{rel}")}));
            prior = Some(json!(snap));
        }
        out.insert(
            format!("{table}/metadata/version-hint.text"),
            format!("{}\n", gens.len()).into(),
        );
    }
    let mut bindings = Vec::new();
    for (i, table) in TABLES.into_iter().enumerate() {
        let history = index["tables"][i]
            .as_array()
            .ok_or("missing table versions")?;
        let latest = history.last().ok_or("missing current snapshot")?;
        bindings.push(json!({"name":table,"table-uuid":latest["uuid"],"snapshot-id":latest["id"],"metadata-uri":format!("{root}/{table}/metadata/v{}.metadata.json",history.len())}));
    }
    let stated = number(&bindings[1]["snapshot-id"])?;
    let inferred = number(&bindings[2]["snapshot-id"])?;
    let sql = format!(
        "SELECT * FROM facts_stated FOR VERSION AS OF {stated}\nUNION ALL\nSELECT * FROM facts_inferred FOR VERSION AS OF {inferred}\n"
    );
    out.insert("aligned.sql".into(), sql.into());
    out.insert("alignment.json".into(),serde_json::to_vec(&json!({"source":index["source"],"authorization-domain":index["authorization-domain"],"tables":bindings}))?.into());
    Ok(out)
}
