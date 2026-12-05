//! Trusted local raw archive with a recoverable copy in backend-owned storage.
use ontobase_runtime::{
    OntoBase,
    memory_stream::{RawArchive, Sample},
};
use ontobase_storage_local::RawInputDirectory;
use ontobase_traits::*;
use std::path::Path;

pub(super) struct LocalInput {
    raw: RawInputDirectory,
    host: OntoBase,
    source: BranchVersion,
}
impl LocalInput {
    pub(super) fn new(path: &Path, host: OntoBase, source: BranchVersion) -> Self {
        Self {
            raw: RawInputDirectory::new(path),
            host,
            source,
        }
    }
    async fn present(&self, p: [u8; 32], seq: u64) -> Result<Option<Bytes>> {
        let local = self.raw.read(&p, seq)?;
        let retained = self
            .host
            .storage()
            .retained_stream_input(&self.source, p, seq)
            .await?;
        if let (Some(a), Some(b)) = (&local, &retained)
            && a != b
        {
            return Err(Error::IdempotencyConflict);
        }
        Ok(local.or(retained))
    }
}
fn partition_id(partition: &[u8]) -> Result<[u8; 32]> {
    partition
        .try_into()
        .map_err(|_| crate::invalid("raw input", "expected 32-byte partition"))
}
fn encode(s: Sample) -> Bytes {
    let mut b = [0; 25];
    b[..8].copy_from_slice(&s.seq.to_be_bytes());
    b[8..16].copy_from_slice(&s.at.0.to_be_bytes());
    b[16..24].copy_from_slice(&s.value.to_be_bytes());
    b[24] = u8::from(s.restart_window);
    Bytes::copy_from_slice(&b)
}
fn decode(seq: u64, r: &[u8]) -> Result<Sample> {
    if r.len() != 25 || r[..8] != seq.to_be_bytes() || r[24] > 1 {
        return Err(crate::invalid("raw input", "invalid retained sample"));
    }
    let mut ts = [0; 8];
    ts.copy_from_slice(&r[8..16]);
    let mut value = [0; 8];
    value.copy_from_slice(&r[16..24]);
    Ok(Sample {
        seq,
        at: TimestampNs(i64::from_be_bytes(ts)),
        value: i64::from_be_bytes(value),
        restart_window: r[24] != 0,
    })
}
#[async_trait]
impl RawArchive for LocalInput {
    async fn acknowledge(
        &self,
        partition: &[u8],
        s: Sample,
        control: &ActionControl,
    ) -> Result<()> {
        control.check()?;
        let p = partition_id(partition)?;
        let record = encode(s);
        if self
            .present(p, s.seq)
            .await?
            .is_some_and(|previous| previous != record)
        {
            return Err(Error::IdempotencyConflict);
        }
        self.raw.acknowledge(&p, s.seq, &record)?;
        self.host
            .storage()
            .retain_stream_input(&self.source, p, s.seq, record)
            .await
    }
    async fn read(
        &self,
        partition: &[u8],
        first: u64,
        limit: usize,
        control: &ActionControl,
    ) -> Result<Vec<Sample>> {
        if limit > 4096 {
            return Err(crate::invalid("raw telemetry page", "exceeds limit"));
        }
        let p = partition_id(partition)?;
        let mut page = Vec::new();
        for index in 0..limit {
            control.check()?;
            let Some(seq) = first.checked_add(index as u64) else {
                break;
            };
            let Some(record) = self.present(p, seq).await? else {
                break;
            };
            page.push(decode(seq, &record)?);
        }
        Ok(page)
    }
}
