#![forbid(unsafe_code)]
mod avro;
mod data;
mod iceberg;

use parquet_variant::Variant;
use serde_json::{Value, json};
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

type Result<T, E = Box<dyn Error>> = std::result::Result<T, E>;

fn new_file(path: &Path) -> Result<File> {
    Ok(OpenOptions::new().write(true).create_new(true).open(path)?)
}

fn file_uri(root: &Path) -> Result<String> {
    let abs = root.canonicalize()?;
    let name = abs.to_str().ok_or("non-UTF-8 fixture location")?;
    let normalized = name
        .strip_prefix(r"\\?\")
        .unwrap_or(name)
        .replace('\\', "/");
    let mut uri = String::from("file://");
    if !normalized.starts_with('/') {
        uri.push('/');
    }
    for byte in normalized.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/:".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            use std::fmt::Write;
            write!(uri, "%{byte:02X}")?;
        }
    }
    Ok(uri)
}

fn resolve(root: &Path, uri: &str, link: &Value) -> Result<PathBuf> {
    let relative = link
        .as_str()
        .ok_or("missing URI")?
        .strip_prefix(uri)
        .and_then(|s| s.strip_prefix('/'))
        .ok_or("outside table URI")?;
    if !relative.split('/').all(|p| {
        !p.is_empty()
            && p != "."
            && p != ".."
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
    }) {
        return Err("not a fixture-relative path".into());
    }
    Ok(root.join(relative))
}

fn verify(root: &Path) -> Result<()> {
    let metadata: Value =
        serde_json::from_slice(&fs::read(root.join("metadata/v2.metadata.json"))?)?;
    let uri = metadata["location"].as_str().ok_or("table location")?;
    assert_eq!(metadata["format-version"], 3);
    assert_eq!(metadata["next-row-id"], 4);
    assert_eq!(metadata["schemas"][0], iceberg::table_schema());
    let expected = json!([
        [11, "lake", 0, 1],
        [12, -42, 1, 1],
        [21, null, 2, 2],
        [22, true, 3, 2]
    ]);
    for (i, snap) in iceberg::IDS.into_iter().enumerate() {
        let s = metadata["snapshots"]
            .as_array()
            .ok_or("snapshots")?
            .iter()
            .find(|s| s["snapshot-id"] == snap)
            .ok_or("snapshot missing")?;
        let mut actual = Vec::new();
        let list = avro::read(
            &resolve(root, uri, &s["manifest-list"])?,
            &iceberg::list_schema(),
        )?;
        for manifest in list {
            let manifest_path = resolve(root, uri, &manifest["manifest_path"])?;
            assert_eq!(
                fs::metadata(&manifest_path)?.len(),
                manifest["manifest_length"]
                    .as_u64()
                    .ok_or("manifest length")?
            );
            let mut base = manifest["first_row_id"].as_i64().ok_or("manifest row id")?;
            for entry in avro::read(&manifest_path, &iceberg::manifest_schema())? {
                assert_eq!(entry["status"], 1);
                assert!(entry["sequence_number"].is_null());
                let file = &entry["data_file"];
                assert!(file["first_row_id"].is_null());
                let path = resolve(root, uri, &file["file_path"])?;
                assert_eq!(
                    fs::metadata(&path)?.len(),
                    file["file_size_in_bytes"].as_u64().ok_or("data length")?
                );
                let rows = data::read(&path)?;
                assert_eq!(
                    rows.len() as u64,
                    file["record_count"].as_u64().ok_or("row count")?
                );
                for (id, val) in rows {
                    actual.push(json!([id, val, base, manifest["sequence_number"]]));
                    base += 1;
                }
            }
        }
        actual.sort_by_key(|row| row[0].as_i64());
        assert_eq!(
            &actual,
            &expected.as_array().ok_or("fixture oracle")?[..2 * (i + 1)]
        );
        println!("snapshot={snap} rows={}", Value::Array(actual));
    }
    let stats = &metadata["statistics"][0];
    let puffin = fs::read(resolve(root, uri, &stats["statistics-path"])?)?;
    assert_eq!(
        puffin.len() as u64,
        stats["file-size-in-bytes"].as_u64().ok_or("puffin size")?
    );
    let tail = puffin.len() - 12;
    let length = u32::from_le_bytes(puffin[tail..tail + 4].try_into()?) as usize;
    assert_eq!(
        length as u64 + 16,
        stats["file-footer-size-in-bytes"]
            .as_u64()
            .ok_or("footer size")?
    );
    assert_eq!(&puffin[..4], b"PFA1");
    assert_eq!(&puffin[tail - length - 4..tail - length], b"PFA1");
    assert_eq!(&puffin[tail + 4..], b"\0\0\0\0PFA1");
    let footer: Value = serde_json::from_slice(&puffin[tail - length..tail])?;
    let blob = &footer["blobs"][0];
    assert_eq!(blob["type"], "org.ontobase.fixture.marker.v1");
    assert_eq!(blob["fields"], json!([10]));
    assert_eq!(blob["snapshot-id"], 202);
    assert_eq!(blob["sequence-number"], 2);
    assert_eq!(blob["offset"], 4);
    assert_eq!(blob["length"], 20);
    assert_eq!(&puffin[4..24], b"ontobase-variant-202");
    println!("rust_readback=ok avro_codec=null inherited_lineage=true statistics_blobs=1");
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let first = args
        .next()
        .ok_or("supply a new output directory or --verify DIR")?;
    if first == "--verify" {
        return verify(Path::new(&args.next().ok_or("missing table path")?));
    }
    let root = Path::new(&first);
    fs::create_dir_all(root)?;
    if fs::read_dir(root)?.next().is_some() {
        return Err("output directory must be empty".into());
    }
    let uri = args.next().map(Ok).unwrap_or_else(|| file_uri(root))?;
    if args.next().is_some() {
        return Err("unexpected arguments".into());
    }
    fs::create_dir(root.join("data"))?;
    fs::create_dir(root.join("metadata"))?;
    data::write(
        &root.join("data/101.parquet"),
        &[(11, Variant::from("lake")), (12, Variant::Int64(-42))],
    )?;
    data::write(
        &root.join("data/202.parquet"),
        &[(21, Variant::Null), (22, Variant::BooleanTrue)],
    )?;
    data::write(
        &root.join("data/unlisted.parquet"),
        &[(777, Variant::from("unlisted"))],
    )?;
    iceberg::write(root, &uri)?;
    verify(root)
}
