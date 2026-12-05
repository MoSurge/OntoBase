use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
};

use super::*;

fn io(e: std::io::Error) -> Error {
    backend("bundle object I/O", e)
}
fn db(e: fjall::Error) -> Error {
    backend("bundle transfer", e)
}

fn transfer_key(kind: u8, scope: &[u8; 10], v: &BranchVersion, id: &Digest) -> Vec<u8> {
    [
        &[kind][..],
        scope,
        &v.head.0.to_be_bytes(),
        &v.schema.0.to_be_bytes(),
        id,
    ]
    .concat()
}

impl LocalStorage {
    pub(super) fn save_export_objects(
        &self,
        source: &BranchVersion,
        m: &BundleManifest,
        objects: &Objects,
        max_chunk: u32,
    ) -> Result<()> {
        let branch = self.active_branch(&source.branch)?;
        let mut batch = self.batch();
        std::fs::create_dir_all(&self.bundle_dir).map_err(io)?;
        for o in &m.objects {
            let key = transfer_key(b'E', &branch.scope, source, &o.digest);
            let mut receipt = Vec::from(max_chunk.min(MAX_CHUNK).to_be_bytes());
            receipt.extend(o.length.to_be_bytes());
            if let BundleObjectKind::Segment { id, node_count } = o.kind {
                receipt.push(1);
                receipt.extend(id.0);
                receipt.extend(node_count.to_be_bytes());
            } else {
                receipt.push(0);
                let bytes = objects
                    .get(&o.digest)
                    .ok_or_else(|| corrupt("export bytes missing"))?;
                let path = self
                    .bundle_dir
                    .join(blake3::Hash::from(o.digest).to_hex().as_str());
                if !path.try_exists().map_err(io)? {
                    let mut file = tempfile::NamedTempFile::new_in(&self.bundle_dir).map_err(io)?;
                    file.write_all(bytes).map_err(io)?;
                    file.as_file().sync_all().map_err(io)?;
                    match file.persist_noclobber(&path) {
                        Ok(_) => {}
                        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(io(e.error)),
                    }
                }
                // Reuse requires the same bytes, including when a prior process
                // left a damaged cached export or won the no-clobber race.
                let file = File::open(&path).map_err(io)?;
                if file.metadata().map_err(io)?.len() != o.length
                    || blake3::Hasher::new()
                        .update_reader(file)
                        .map_err(io)?
                        .finalize()
                        .as_bytes()
                        != &o.digest
                {
                    return Err(corrupt("cached export checksum mismatch"));
                }
            }
            batch.insert(&self.bundle_io, key, receipt);
        }
        #[cfg(unix)]
        File::open(&self.bundle_dir)
            .and_then(|d| d.sync_all())
            .map_err(io)?;
        crate::persist(batch)
    }

    pub(crate) fn read_export_chunk(
        &self,
        source: &BranchVersion,
        object: &BundleObject,
        offset: u64,
        length: u32,
    ) -> Result<Bytes> {
        let branch = self.active_branch(&source.branch)?;
        self.pinned_version(source)?;
        let key = transfer_key(b'E', &branch.scope, source, &object.digest);
        let receipt = self
            .bundle_io
            .get(key)
            .map_err(db)?
            .ok_or(Error::PermissionDenied)?;
        let mut r = Cursor(&receipt);
        let cap = u32::from_be_bytes(r.array()?);
        let len = u64::from_be_bytes(r.array()?);
        if len != object.length
            || length == 0
            || length > cap
            || offset.checked_add(length.into()).is_none_or(|v| v > len)
        {
            return Err(invalid("bundle range", "outside object or transfer budget"));
        }
        if r.flag()? {
            let id = SegmentId(r.array()?);
            let nodes = u32::from_be_bytes(r.array()?);
            if object.kind
                != (BundleObjectKind::Segment {
                    id,
                    node_count: nodes,
                })
            {
                return Err(corrupt("segment descriptor mismatch"));
            }
            let segment = self.segments.open(id)?;
            return segment
                .contents
                .get(offset as usize..offset as usize + length as usize)
                .map(Bytes::copy_from_slice)
                .ok_or_else(|| corrupt("segment range"));
        }
        let path = self
            .bundle_dir
            .join(blake3::Hash::from(object.digest).to_hex().as_str());
        let mut file = File::open(path).map_err(io)?;
        file.seek(SeekFrom::Start(offset)).map_err(io)?;
        let mut bytes = vec![0; length as usize];
        file.read_exact(&mut bytes).map_err(io)?;
        Ok(bytes.into())
    }

    // A fixed-size page carries one validity bit per staged byte. Sparse writes
    // never allocate an object-sized buffer, and all overlapping bytes must agree.
    pub(crate) fn receive_chunk(
        &self,
        target: &BranchVersion,
        m: &BundleManifest,
        c: BundleChunk,
        limits: BundleLimits,
    ) -> Result<()> {
        matches_tenant(target, m)?;
        validate_manifest(m, limits)?;
        let obj = m
            .objects
            .iter()
            .find(|o| o.digest == c.digest)
            .ok_or_else(|| corrupt("undeclared chunk"))?;
        let n = c.bytes.len() as u64;
        if n == 0
            || n > u64::from(limits.max_chunk_bytes.min(MAX_CHUNK))
            || c.offset.checked_add(n).is_none_or(|v| v > obj.length)
        {
            return Err(invalid("bundle chunk", "range exceeds object or budget"));
        }
        let _guard = self.writer()?;
        let branch = self.active_branch(&target.branch)?;
        branch.compare(target)?;
        let prefix = [
            transfer_key(b'S', &branch.scope, target, &m.root).as_slice(),
            &c.digest,
        ]
        .concat();
        let mut input = c.bytes.as_ref();
        let mut pos = c.offset;
        let mut batch = self.batch();
        while !input.is_empty() {
            let page = pos / PAGE;
            let start = (pos % PAGE) as usize;
            let size = (obj.length - page * PAGE).min(PAGE) as usize;
            let mask_len = size.div_ceil(8);
            let key = offset_key(&prefix, page);
            let mut bytes = self
                .bundle_io
                .get(&key)
                .map_err(db)?
                .map_or_else(|| vec![0; mask_len + size], |v| v.to_vec());
            if bytes.len() != mask_len + size {
                return Err(corrupt("staged page length"));
            }
            let (mask, data) = bytes.split_at_mut(mask_len);
            let take = input.len().min(size - start);
            for (i, &b) in (start..start + take).zip(input) {
                let bit = 1u8 << (i % 8);
                if mask[i / 8] & bit != 0 && data[i] != b {
                    return Err(Error::IdempotencyConflict);
                }
                mask[i / 8] |= bit;
                data[i] = b;
            }
            batch.insert(&self.bundle_io, key, bytes);
            pos += take as u64;
            input = &input[take..];
        }
        crate::persist(batch)?;
        #[cfg(test)]
        crate::recovery_tests::crash_at("bundle-staged");
        Ok(())
    }

    pub(super) fn staged_objects(
        &self,
        scope: &[u8; 10],
        target: &BranchVersion,
        m: &BundleManifest,
    ) -> Result<Objects> {
        let mut out = Objects::new();
        for o in &m.objects {
            let prefix = [
                transfer_key(b'S', scope, target, &m.root).as_slice(),
                &o.digest,
            ]
            .concat();
            let mut data = Vec::new();
            for page in 0..o.length.div_ceil(PAGE) {
                let row = self
                    .bundle_io
                    .get(offset_key(&prefix, page))
                    .map_err(db)?
                    .ok_or_else(|| corrupt("missing staged bundle page"))?;
                let size = (o.length - page * PAGE).min(PAGE) as usize;
                if row.len() != size + size.div_ceil(8) {
                    return Err(corrupt("staged page length"));
                }
                let (mask, payload) = row.split_at(size.div_ceil(8));
                if mask[..size / 8].iter().any(|x| *x != 255)
                    || (!size.is_multiple_of(8) && mask[size / 8] != (1 << (size % 8)) - 1)
                {
                    return Err(corrupt("incomplete staged page"));
                }
                data.try_reserve(size)
                    .map_err(|_| invalid("bundle", "memory budget exceeded"))?;
                data.extend(payload);
            }
            if digest(&data) != o.digest {
                return Err(corrupt("staged object content address mismatch"));
            }
            out.insert(o.digest, Bytes::from(data));
        }
        Ok(out)
    }
}
