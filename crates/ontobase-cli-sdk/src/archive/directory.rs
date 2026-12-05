//! Trusted local transfer. Only fixed names and derived hexadecimal digests enter the directory.
use super::*;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::Path,
};

fn file_error(_: std::io::Error) -> Error {
    invalid("bundle directory", "local file operation failed")
}
fn create(path: &Path) -> Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(file_error)
}
fn field<'a>(object: &'a Value, name: &str) -> Result<&'a str> {
    object[name]
        .as_str()
        .ok_or_else(|| invalid("artifact", "invalid backend response"))
}
/// Publish the complete, verified directory in one rename on the target filesystem.
pub async fn export(
    host: &OntoBase,
    ctx: &AuthContext,
    path: &Path,
    control: &ActionControl,
) -> Result<Value> {
    let archives = Archives::default();
    let issued = archives
        .run(host, ctx, Operation::ExportBundle {}, control)
        .await?;
    let bytes = decode64(field(&issued, "root")?, ROOT_BYTES)?;
    let manifest = root::decode(&bytes)?;
    let handle = field(&issued, "handle")?;
    if path.try_exists().map_err(file_error)? {
        return Err(invalid("bundle directory", "destination already exists"));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let staging = tempfile::Builder::new()
        .prefix(".ontobase-export-")
        .tempdir_in(parent)
        .map_err(file_error)?;
    for object in manifest
        .objects
        .iter()
        .filter(|o| o.kind != BundleObjectKind::Manifest)
    {
        let name = blake3::Hash::from_bytes(object.digest).to_hex().to_string();
        let mut file = create(&staging.path().join(&name))?;
        let mut hash = blake3::Hasher::new();
        let mut offset = 0;
        while offset < object.length {
            let length = (object.length - offset).min(LIMITS.max_chunk_bytes.into()) as u32;
            let chunk = archives
                .run(
                    host,
                    ctx,
                    Operation::ReadChunk {
                        handle: handle.into(),
                        object: name.clone(),
                        offset,
                        length,
                    },
                    control,
                )
                .await?;
            let data = decode64(field(&chunk, "data")?, length as usize)?;
            hash.update(&data);
            file.write_all(&data).map_err(file_error)?;
            offset += u64::from(length);
        }
        if hash.finalize().as_bytes() != &object.digest {
            return Err(invalid("bundle", "object checksum mismatch"));
        }
        file.sync_all().map_err(file_error)?;
    }
    let mut file = create(&staging.path().join("root"))?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(file_error)?;
    drop(file);
    control.check()?;
    #[cfg(unix)]
    File::open(staging.path())
        .and_then(|f| f.sync_all())
        .map_err(file_error)?;
    std::fs::rename(staging.path(), path).map_err(file_error)?;
    #[cfg(unix)]
    File::open(parent)
        .and_then(|f| f.sync_all())
        .map_err(file_error)?;
    Ok(
        json!({"root":blake3::Hash::from_bytes(manifest.root).to_hex().as_str(),"objects":manifest.objects.len()}),
    )
}

pub async fn restore(
    host: &OntoBase,
    ctx: &AuthContext,
    path: &Path,
    key: &str,
    control: &ActionControl,
) -> Result<Value> {
    control.check()?;
    host.security()
        .authorize_bundle(ctx, BundlePermission::Restore)
        .await?;
    let mut bytes = Vec::new();
    File::open(path.join("root"))
        .map_err(file_error)?
        .take(ROOT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(file_error)?;
    let manifest = root::decode(&bytes)?;
    let archives = Archives::default();
    let issued = archives
        .run(
            host,
            ctx,
            Operation::BeginImport {
                root: B64.encode(&bytes),
                key: Some(key.to_owned()),
            },
            control,
        )
        .await?;
    if let Some(receipt) = issued.get("receipt") {
        return Ok(receipt.clone());
    }
    let handle = field(&issued, "handle")?;
    for object in &manifest.objects {
        let name = blake3::Hash::from_bytes(object.digest).to_hex().to_string();
        let mut file = File::open(path.join(if object.kind == BundleObjectKind::Manifest {
            "root"
        } else {
            &name
        }))
        .map_err(file_error)?;
        if file.metadata().map_err(file_error)?.len() != object.length {
            return Err(invalid("bundle", "object length mismatch"));
        }
        let mut offset = 0;
        loop {
            let size = (object.length - offset).min(LIMITS.max_chunk_bytes.into()) as usize;
            let mut data = vec![0; size];
            file.read_exact(&mut data).map_err(file_error)?;
            archives
                .run(
                    host,
                    ctx,
                    Operation::StageChunk {
                        handle: handle.into(),
                        object: name.clone(),
                        offset,
                        data: B64.encode(data),
                    },
                    control,
                )
                .await?;
            offset += size as u64;
            if offset == object.length {
                break;
            }
        }
    }
    archives
        .run(
            host,
            ctx,
            Operation::ImportBundle {
                handle: handle.into(),
                key: key.into(),
            },
            control,
        )
        .await
}
