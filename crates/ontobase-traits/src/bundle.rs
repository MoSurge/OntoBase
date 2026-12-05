use std::{collections::BTreeSet, sync::Arc};

use crate::{BranchName, BranchVersion, Bytes, CommitEpoch, Error, Result, SegmentId};

/// Tokens are issued by storage; their clock and expiration are backend-owned.
#[derive(Debug, Clone)]
pub struct WriteLease {
    pub branch: BranchName,
    pub generation: u64,
    pub token: u64,
    grant: Arc<()>,
}
impl WriteLease {
    /// Mint one process-local handle for a backend-issued fencing token.
    /// A local caller cloning this capability preserves the original grant.
    pub fn issued(branch: BranchName, generation: u64, token: u64) -> Self {
        Self {
            branch,
            generation,
            token,
            grant: Arc::new(()),
        }
    }
    pub fn same_grant(&self, other: &Self) -> bool {
        self.branch == other.branch
            && self.generation == other.generation
            && self.token == other.token
            && Arc::ptr_eq(&self.grant, &other.grant)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundleLimits {
    pub max_objects: usize,
    pub max_bytes: u64,
    pub max_chunk_bytes: u32,
}

/// Raw archives include restricted histories. A row or catalog read grant is insufficient.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BundlePermission {
    Export,
    Restore,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum BundleObjectKind {
    Segment {
        id: SegmentId,
        node_count: u32,
    },
    Dictionary,
    Properties,
    Bitemporal,
    DeltaJournal,
    ReasoningRecovery,
    Ontology,
    Manifest,
    /// An immutable file named by a checked lake publication directory.
    LakeFile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleObject {
    pub kind: BundleObjectKind,
    /// BLAKE3-256 of the complete object's bytes.
    pub digest: [u8; 32],
    pub length: u64,
    /// Unordered dependencies, each named at most once.
    pub references: Vec<[u8; 32]>,
}

/// The root object encodes the source snapshot and authenticates its referenced closure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleManifest {
    pub source: BranchVersion,
    pub rules: [u8; 32],
    pub segment_checkpoint: CommitEpoch,
    pub root: [u8; 32],
    pub objects: Vec<BundleObject>,
}

impl BundleManifest {
    /// Canonical content hashed to name the root. Its own digest and length are excluded
    /// to avoid circular hashing. Other descriptors are ordered by content digest.
    pub fn root_contents(&self, limits: BundleLimits) -> Result<Bytes> {
        self.validate(limits)?;
        let bad = || Error::InvalidInput {
            field: "bundle root",
            reason: "directory exceeds byte budget".into(),
        };
        let mut raw = Vec::new();
        let mut append = |bytes: &[u8]| -> Result<()> {
            if (raw.len() as u64).saturating_add(bytes.len() as u64) > limits.max_bytes {
                return Err(bad());
            }
            raw.extend_from_slice(bytes);
            Ok(())
        };
        append(b"OntoBase/bundle-root/1")?;
        append(&self.source.branch.tenant.0.to_be_bytes())?;
        append(&(self.source.branch.name.len() as u64).to_be_bytes())?;
        append(self.source.branch.name.as_bytes())?;
        for value in [
            self.source.generation,
            self.source.head.0,
            self.source.schema.0,
            self.segment_checkpoint.0,
        ] {
            append(&value.to_be_bytes())?;
        }
        append(&self.rules)?;
        let mut objects = self.objects.iter().collect::<Vec<_>>();
        objects.sort_by_key(|o| {
            if o.kind == BundleObjectKind::Manifest {
                (0, [0; 32])
            } else {
                (1, o.digest)
            }
        });
        append(&(objects.len() as u64).to_be_bytes())?;
        for o in objects {
            let tag = match o.kind {
                BundleObjectKind::Manifest => 0,
                BundleObjectKind::Segment { .. } => 1,
                BundleObjectKind::Dictionary => 2,
                BundleObjectKind::Properties => 3,
                BundleObjectKind::Bitemporal => 4,
                BundleObjectKind::DeltaJournal => 5,
                BundleObjectKind::ReasoningRecovery => 6,
                BundleObjectKind::Ontology => 7,
                BundleObjectKind::LakeFile => 8,
            };
            append(&[tag])?;
            if tag != 0 {
                append(&o.digest)?;
                append(&o.length.to_be_bytes())?;
            }
            if let BundleObjectKind::Segment { id, node_count } = o.kind {
                append(&id.0)?;
                append(&node_count.to_be_bytes())?;
            }
            append(&(o.references.len() as u64).to_be_bytes())?;
            let mut references = o.references.clone();
            references.sort_unstable();
            for r in &references {
                append(r)?;
            }
        }
        Ok(raw.into())
    }
    /// Check the root descriptor, including its length, before staging or replay lookup.
    /// The supplied content-address function must be BLAKE3-256.
    pub fn verify_root(
        &self,
        limits: BundleLimits,
        blake3_256: impl FnOnce(&[u8]) -> [u8; 32],
    ) -> Result<()> {
        let bytes = self.root_contents(limits)?;
        if self
            .objects
            .iter()
            .find(|o| o.digest == self.root)
            .map(|o| o.length)
            != Some(bytes.len() as u64)
            || blake3_256(&bytes) != self.root
        {
            return Err(Error::InvalidInput {
                field: "bundle root",
                reason: "content address or length mismatch".into(),
            });
        }
        Ok(())
    }

    /// Check size limits and require exactly one reachable, duplicate-free closure.
    /// Publication additionally checks object digests, coverage and typed references.
    pub fn validate(&self, limits: BundleLimits) -> Result<()> {
        let bad = || Error::InvalidInput {
            field: "bundle",
            reason: "invalid reference closure or size".into(),
        };
        if self.objects.len() > limits.max_objects
            || limits.max_chunk_bytes == 0
            || self.segment_checkpoint > self.source.head
        {
            return Err(bad());
        }
        let mut total = 0u64;
        let mut directory_bytes = 0u64;
        let mut objects = std::collections::BTreeMap::new();
        let mut kinds = [false; 7];
        for object in &self.objects {
            match object.kind {
                BundleObjectKind::Manifest if object.digest != self.root => return Err(bad()),
                BundleObjectKind::Manifest => kinds[0] = true,
                BundleObjectKind::Dictionary => kinds[1] = true,
                BundleObjectKind::Properties => kinds[2] = true,
                BundleObjectKind::Bitemporal => kinds[3] = true,
                BundleObjectKind::DeltaJournal => kinds[4] = true,
                BundleObjectKind::ReasoningRecovery => kinds[5] = true,
                BundleObjectKind::Ontology => kinds[6] = true,
                BundleObjectKind::Segment { .. } | BundleObjectKind::LakeFile => {}
            }
            total = total.checked_add(object.length).ok_or_else(bad)?;
            directory_bytes = directory_bytes
                .checked_add((object.references.len() as u64).saturating_mul(32))
                .ok_or_else(bad)?;
            if directory_bytes > limits.max_bytes
                || total > limits.max_bytes
                || objects.insert(object.digest, object).is_some()
                || object.references.len() > self.objects.len()
                || object.references.iter().collect::<BTreeSet<_>>().len()
                    != object.references.len()
            {
                return Err(bad());
            }
        }
        if kinds.contains(&false) {
            return Err(bad());
        }
        if objects.get(&self.root).map(|o| &o.kind) != Some(&BundleObjectKind::Manifest) {
            return Err(bad());
        }
        let mut seen = BTreeSet::from([self.root]);
        let mut pending = vec![self.root];
        while let Some(id) = pending.pop() {
            for &child in &objects.get(&id).ok_or_else(bad)?.references {
                if seen.insert(child) {
                    pending.push(child);
                }
            }
        }
        if seen.len() != objects.len() {
            return Err(bad());
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct BundleChunk {
    pub digest: [u8; 32],
    pub offset: u64,
    pub bytes: Bytes,
}
