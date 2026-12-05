use crate::avro::{self, field, record};
use crate::{Result, new_file};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;

pub const IDS: [i64; 2] = [101, 202];
const TIMES: [i64; 2] = [1_730_000_000_000, 1_730_000_010_000];
// Four frozen OCF synchronization markers, one per file.
const MANIFEST_SYNC: [u128; 2] = [
    0x75115c4c4abd406a99ae013a2725349c,
    0x67af948bf6654013a1514ad0d8854481,
];
const LIST_SYNC: [u128; 2] = [
    0x7c6d31e2e81840a5ad5f8eecd39f8d19,
    0x5c7c079057d1440f991809c0a87fc44e,
];

pub fn table_schema() -> Value {
    json!({"schema-id":0,"type":"struct","fields":[
        {"id":1,"name":"entity_id","required":true,"type":"long"},
        {"id":10,"name":"_variant_overflow","required":true,"type":"variant"}
    ]})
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

pub fn json_file(path: &Path, value: &Value) -> Result<()> {
    let mut f = new_file(path)?;
    serde_json::to_writer_pretty(&mut f, value)?;
    writeln!(f)?;
    f.sync_all()?;
    Ok(())
}

fn puffin(root: &Path, uri: &str) -> Result<Value> {
    let payload = b"ontobase-variant-202";
    let descriptor = json!({"type":"org.ontobase.fixture.marker.v1","fields":[10],"snapshot-id":202,"sequence-number":2});
    let mut blob = descriptor.clone();
    blob["offset"] = json!(4);
    blob["length"] = json!(payload.len());
    let footer = serde_json::to_vec(&json!({"blobs":[blob]}))?;
    let suffix_len = footer.len() + 16;
    let mut f = new_file(&root.join("metadata/202.puffin"))?;
    f.write_all(b"PFA1")?;
    f.write_all(payload)?;
    f.write_all(b"PFA1")?;
    f.write_all(&footer)?;
    f.write_all(&u32::try_from(footer.len())?.to_le_bytes())?;
    f.write_all(&[0; 4])?;
    f.write_all(b"PFA1")?;
    f.sync_all()?;
    Ok(
        json!({"snapshot-id":202,"statistics-path":format!("{uri}/metadata/202.puffin"),
        "file-size-in-bytes":f.metadata()?.len(),"file-footer-size-in-bytes":suffix_len,"blob-metadata":[descriptor]}),
    )
}

pub fn write(root: &Path, uri: &str) -> Result<()> {
    let mut lists = Vec::new();
    let mut snapshots = Vec::new();
    let mut history = Vec::new();
    for (i, snap) in IDS.into_iter().enumerate() {
        let seq = i + 1;
        let first_row_id = 2 * i;
        let data_rel = format!("data/{snap}.parquet");
        let manifest_rel = format!("metadata/{snap}-m0.avro");
        let list_rel = format!("metadata/snap-{snap}.avro");
        let file_size = fs::metadata(root.join(&data_rel))?.len();
        let entry = json!({"status":1,"snapshot_id":snap,"sequence_number":null,"file_sequence_number":null,
            "data_file":{"content":0,"file_path":format!("{uri}/{data_rel}"),"file_format":"PARQUET","partition":{},
            "record_count":2,"file_size_in_bytes":file_size,"first_row_id":null}});
        let properties = json!({"schema":table_schema().to_string(),"schema-id":"0","partition-spec":"[]",
            "partition-spec-id":"0","format-version":"3","content":"data"});
        avro::write(
            &root.join(&manifest_rel),
            &manifest_schema(),
            &properties,
            &[entry],
            MANIFEST_SYNC[i],
        )?;
        lists.push(json!({"manifest_path":format!("{uri}/{manifest_rel}"),"manifest_length":fs::metadata(root.join(&manifest_rel))?.len(),
            "partition_spec_id":0,"content":0,"sequence_number":seq,"min_sequence_number":seq,
            "added_snapshot_id":snap,"added_files_count":1,"existing_files_count":0,"deleted_files_count":0,
            "added_rows_count":2,"existing_rows_count":0,"deleted_rows_count":0,"first_row_id":first_row_id}));
        let list_properties = json!({"snapshot-id":snap.to_string(),"sequence-number":seq.to_string(),
            "parent-snapshot-id":if i==0 {"null"} else {"101"}, "first-row-id":first_row_id.to_string(),"format-version":"3"});
        avro::write(
            &root.join(&list_rel),
            &list_schema(),
            &list_properties,
            &lists,
            LIST_SYNC[i],
        )?;
        let mut snapshot = json!({"snapshot-id":snap,"sequence-number":seq,"timestamp-ms":TIMES[i],"schema-id":0,
            "manifest-list":format!("{uri}/{list_rel}"),"first-row-id":first_row_id,"added-rows":2,
            "summary":{"operation":"append","added-data-files":"1","added-records":"2",
                       "total-data-files":seq.to_string(),"total-records":(2*seq).to_string()}});
        if i > 0 {
            snapshot["parent-snapshot-id"] = json!(IDS[i - 1]);
        }
        snapshots.push(snapshot);
        history.push(json!({"timestamp-ms":TIMES[i],"snapshot-id":snap}));
        let mut metadata = json!({"format-version":3,"table-uuid":"48bd034a-83e9-4425-9cae-06c1dcaa2d05",
            "location":uri,"last-sequence-number":seq,"last-updated-ms":TIMES[i],"last-column-id":10,
            "current-schema-id":0,"schemas":[table_schema()],"default-spec-id":0,
            "partition-specs":[{"spec-id":0,"fields":[]}],"last-partition-id":999,
            "default-sort-order-id":0,"sort-orders":[{"order-id":0,"fields":[]}],"properties":{},
            "next-row-id":2*seq,"current-snapshot-id":snap,"snapshots":snapshots,
            "snapshot-log":history,"metadata-log":[],"refs":{"main":{"snapshot-id":snap,"type":"branch"}}});
        if i > 0 {
            metadata["metadata-log"] = json!([{"timestamp-ms":TIMES[i-1],"metadata-file":format!("{uri}/metadata/v{i}.metadata.json")}]);
            metadata["statistics"] = json!([puffin(root, uri)?]);
        }
        json_file(
            &root.join(format!("metadata/v{seq}.metadata.json")),
            &metadata,
        )?;
    }
    // HadoopTables discovers the immutable current metadata via its version hint.
    let mut hint = new_file(&root.join("metadata/version-hint.text"))?;
    writeln!(hint, "2")?;
    hint.sync_all()?;
    Ok(())
}
