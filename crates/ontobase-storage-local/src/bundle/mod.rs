//! Portable branch histories. Descriptors authenticate immutable files and scoped
//! versioned row streams. Transport and validation never grant a write lease.
mod certificates;
mod image;
mod restore;
mod stream;
pub use stream::RawInputDirectory;
#[cfg(test)]
mod tests;
mod transfer;

use std::collections::{BTreeMap, BTreeSet};

use ontobase_segment::witness::{Cursor, frame};
use ontobase_traits::*;

use crate::{LocalStorage, backend, corrupt, invalid};

type Digest = [u8; 32];
type Objects = BTreeMap<Digest, Bytes>;
const PAGE: u64 = 64 * 1024;
const MAX_CHUNK: u32 = 16 * 1024 * 1024;

fn digest(bytes: &[u8]) -> Digest {
    *blake3::hash(bytes).as_bytes()
}

fn coverage(source: &BranchVersion, rules: Digest, checkpoint: CommitEpoch) -> Result<Vec<u8>> {
    let mut h = b"OntoBase/branch-components/1".to_vec();
    h.extend(source.branch.tenant.0.to_be_bytes());
    frame(&mut h, source.branch.name.as_bytes())?;
    for n in [
        source.generation,
        source.head.0,
        source.schema.0,
        checkpoint.0,
    ] {
        h.extend(n.to_be_bytes());
    }
    h.extend(rules);
    Ok(h)
}

fn group(kind: &BundleObjectKind) -> Result<u8> {
    Ok(match kind {
        BundleObjectKind::Dictionary => 1,
        BundleObjectKind::Properties => 2,
        BundleObjectKind::Bitemporal => 3,
        BundleObjectKind::DeltaJournal => 4,
        BundleObjectKind::ReasoningRecovery => 5,
        BundleObjectKind::Ontology => 6,
        _ => return Err(corrupt("unexpected bundle group")),
    })
}

fn validate_manifest(m: &BundleManifest, limits: BundleLimits) -> Result<()> {
    m.verify_root(limits, digest)?;
    // This profile lists the complete closure directly in its root. Disallow
    // back edges, typed payloads with hidden dependencies and duplicate groups.
    let mut groups = BTreeSet::new();
    let mut segments = BTreeSet::new();
    for o in &m.objects {
        if o.digest == m.root {
            if o.references.len() + 1 != m.objects.len() || o.references.contains(&m.root) {
                return Err(corrupt("incomplete bundle directory"));
            }
        } else if !o.references.is_empty() {
            return Err(corrupt("unexpected child reference"));
        } else {
            match &o.kind {
                BundleObjectKind::Segment { id, .. } if segments.insert(*id) => {}
                BundleObjectKind::LakeFile => {}
                kind if groups.insert(group(kind)?) => {}
                _ => return Err(corrupt("duplicate bundle component")),
            }
        }
    }
    Ok(())
}

fn matches_tenant(target: &BranchVersion, manifest: &BundleManifest) -> Result<()> {
    if target.branch.tenant != manifest.source.branch.tenant {
        return Err(Error::PermissionDenied);
    }
    Ok(())
}

fn offset_key(prefix: &[u8], n: u64) -> Vec<u8> {
    [prefix, &n.to_be_bytes()].concat()
}

fn int(b: &[u8]) -> Result<u64> {
    Ok(u64::from_be_bytes(crate::record::fixed(b)?))
}
