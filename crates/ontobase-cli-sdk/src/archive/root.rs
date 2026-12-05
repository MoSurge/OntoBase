use super::*;

struct Cursor<'a>(&'a [u8]);
impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let (value, tail) = self.0.split_at_checked(len).ok_or_else(bad_root)?;
        self.0 = tail;
        Ok(value)
    }
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| bad_root())
    }
    fn word(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.fixed()?))
    }
    fn count(&mut self, max: usize) -> Result<usize> {
        usize::try_from(self.word()?)
            .ok()
            .filter(|n| *n <= max)
            .ok_or_else(bad_root)
    }
}
fn bad_root() -> Error {
    invalid("bundle root", "invalid root/1 directory")
}

/// Accept only the canonical representation emitted by BundleManifest.
pub(super) fn decode(bytes: &[u8]) -> Result<BundleManifest> {
    if bytes.len() > ROOT_BYTES {
        return Err(bad_root());
    }
    let root = *blake3::hash(bytes).as_bytes();
    let mut input = Cursor(bytes);
    let magic = b"OntoBase/bundle-root/1";
    if input.take(magic.len())? != magic {
        return Err(bad_root());
    }
    let tenant = TenantId(u16::from_be_bytes(input.fixed()?));
    let length = input.count(255)?;
    let name = std::str::from_utf8(input.take(length)?).map_err(|_| bad_root())?;
    if name.is_empty() {
        return Err(bad_root());
    }
    let source = BranchVersion {
        branch: BranchName {
            tenant,
            name: name.into(),
        },
        generation: input.word()?,
        head: CommitEpoch(input.word()?),
        schema: SchemaEpoch(input.word()?),
    };
    let segment_checkpoint = CommitEpoch(input.word()?);
    let rules = input.fixed()?;
    let n = input.count(LIMITS.max_objects)?;
    let mut objects = Vec::with_capacity(n);
    for _ in 0..n {
        let [tag] = input.fixed()?;
        let (digest, length) = if tag == 0 {
            (root, bytes.len() as u64)
        } else {
            (input.fixed()?, input.word()?)
        };
        let kind = match tag {
            0 => BundleObjectKind::Manifest,
            1 => BundleObjectKind::Segment {
                id: SegmentId(input.fixed()?),
                node_count: u32::from_be_bytes(input.fixed()?),
            },
            2 => BundleObjectKind::Dictionary,
            3 => BundleObjectKind::Properties,
            4 => BundleObjectKind::Bitemporal,
            5 => BundleObjectKind::DeltaJournal,
            6 => BundleObjectKind::ReasoningRecovery,
            7 => BundleObjectKind::Ontology,
            8 => BundleObjectKind::LakeFile,
            _ => return Err(bad_root()),
        };
        let links = input.count(n)?;
        let refs = input.take(links.checked_mul(32).ok_or_else(bad_root)?)?;
        let references = refs.as_chunks::<32>().0.to_vec();
        objects.push(BundleObject {
            digest,
            length,
            kind,
            references,
        });
    }
    let manifest = BundleManifest {
        source,
        rules,
        segment_checkpoint,
        root,
        objects,
    };
    if !input.0.is_empty() || manifest.root_contents(LIMITS)?.as_ref() != bytes {
        return Err(bad_root());
    }
    Ok(manifest)
}
