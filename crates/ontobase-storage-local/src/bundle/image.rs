use fjall::{Keyspace, Readable};
use ontobase_segment::witness::write_fact;

use super::*;
use crate::manifest;

pub(super) const DICTIONARY: u8 = 1;
pub(super) const PROPERTIES: u8 = 2;
pub(super) const FACT: u8 = 3;
pub(super) const HISTORY: u8 = 4;
pub(super) const JOURNAL: u8 = 5;
pub(super) const MEDIA: u8 = 6;
pub(super) const COMPACTION: u8 = 7;
pub(super) const ACTION_RECEIPTS: u8 = 8;
pub(super) const ACTION_IDS: u8 = 9;
pub(super) const ORIGINS: u8 = 10;
pub(super) const MEMORY_SLOTS: u8 = 11;
pub(super) const MEMORY_RECEIPTS: u8 = 12;
pub(super) const MEMORY_CHECKPOINTS: u8 = 13;
pub(super) const MEMORY_DEPENDENTS: u8 = 14;
pub(super) const INFERENCE: u8 = 15;
pub(super) const SCHEMA: u8 = 16;
pub(super) const MODEL: u8 = 17;
pub(super) const CONFIG: u8 = 18;
pub(super) const PUBLICATION: u8 = 19;
pub(super) const LAKE_TREE: u8 = 20;
pub(super) const STREAM_INPUT: u8 = 21;
pub(super) const RDF_JOURNAL: u8 = 22;
pub(super) const RDF_RECEIPTS: u8 = 23;

pub(super) fn table_group(tag: u8) -> Result<u8> {
    Ok(match tag {
        DICTIONARY => 1,
        PROPERTIES => 2,
        FACT => 3,
        HISTORY..=MEMORY_DEPENDENTS
        | PUBLICATION
        | LAKE_TREE
        | STREAM_INPUT
        | RDF_JOURNAL
        | RDF_RECEIPTS => 4,
        INFERENCE => 5,
        SCHEMA | MODEL | CONFIG => 6,
        _ => return Err(corrupt("unknown bundle table")),
    })
}

impl LocalStorage {
    pub(super) fn table(&self, id: u8) -> Result<&Keyspace> {
        Ok(match id {
            DICTIONARY => self.dictionary.space(),
            PROPERTIES => &self.properties,
            HISTORY => &self.history,
            JOURNAL => &self.journal,
            RDF_JOURNAL => &self.rdf_journal,
            RDF_RECEIPTS => &self.rdf_receipts,
            MEDIA => &self.media_journal,
            COMPACTION => &self.compaction_index,
            ACTION_RECEIPTS => &self.action_receipts,
            ACTION_IDS => &self.action_ids,
            ORIGINS => &self.extraction_origins,
            MEMORY_SLOTS => &self.memory_slots,
            MEMORY_RECEIPTS => &self.memory_receipts,
            MEMORY_CHECKPOINTS => &self.memory_checkpoints,
            MEMORY_DEPENDENTS => &self.memory_dependents,
            INFERENCE => &self.inference,
            SCHEMA => &self.schemas,
            MODEL => &self.models,
            PUBLICATION => &self.lake_publications,
            _ => return Err(corrupt("unrecognized scoped table")),
        })
    }

    pub(crate) fn capture_bundle(
        &self,
        source: &BranchVersion,
        limits: BundleLimits,
    ) -> Result<BundleManifest> {
        let snapshot = self.pinned_version(source)?;
        let branch = self.active_branch(&source.branch)?;
        // Take the physical snapshot under the same critical section as cursor,
        // dictionary and recovery writes. Some of those do not advance Stated E.
        let (_guard, instant) = {
            let guard = self.writer()?;
            branch.compare(source)?;
            (guard, self.db.snapshot())
        };
        let rules = self
            .read_entailed_checkpoint(&source.branch, Some(source.head))?
            .map_or([0; 32], |p| p.rules);
        let config = instant
            .get(&self.settings, b"format-pos")
            .map_err(|e| backend("bundle format", e))?
            .ok_or_else(|| corrupt("missing physical format"))?;
        let raw_inputs = self.capture_streams(&branch.scope, limits.max_bytes)?;
        drop(_guard);
        let header = coverage(source, rules, snapshot.segment_checkpoint)?;
        let mut writer = ImageWriter::new(&header, limits)?;
        let mut config = config.to_vec();
        if config.first() == Some(&3)
            && instant
                .prefix(&self.rdf_journal, branch.scope)
                .next()
                .is_none()
        {
            config[0] = 2;
        }
        writer.row(CONFIG, b"format-pos", &config)?;
        for (partition, records) in &raw_inputs {
            for (seq, sample) in records.iter().enumerate() {
                writer.row(
                    STREAM_INPUT,
                    &[partition.as_slice(), &(seq as u64).to_be_bytes()].concat(),
                    sample,
                )?;
            }
        }
        let mut schemas = BTreeSet::new();
        let mut segments = BTreeSet::new();
        let mut lakes = BTreeSet::new();
        let mut recorded_lakes = Vec::new();
        let mut declared_lakes = Vec::new();
        for t in [
            DICTIONARY,
            PROPERTIES,
            HISTORY,
            JOURNAL,
            RDF_JOURNAL,
            RDF_RECEIPTS,
            MEDIA,
            COMPACTION,
            ACTION_RECEIPTS,
            ACTION_IDS,
            ORIGINS,
            MEMORY_SLOTS,
            MEMORY_RECEIPTS,
            MEMORY_CHECKPOINTS,
            MEMORY_DEPENDENTS,
            INFERENCE,
            PUBLICATION,
        ] {
            for row in instant.prefix(self.table(t)?, branch.scope) {
                let (key, value) = row
                    .into_inner()
                    .map_err(|e| backend("export scoped rows", e))?;
                let k = &key[branch.scope.len()..];
                match t {
                    MEMORY_CHECKPOINTS if k.len() == 32 => {
                        let p = crate::record::fixed(k)?;
                        let samples = raw_inputs.get(&p).ok_or(Error::Unsupported {
                            operation: "self-contained export of an external raw stream",
                        })?;
                        super::stream::verify_checkpoint(&p, samples, &value)?;
                    }
                    HISTORY => {
                        let state = manifest::decode(&source.branch, CommitEpoch(int(k)?), &value)?;
                        schemas.insert(state.schema.0);
                        segments.extend(state.segments.iter().copied());
                        if let Some(l) = state.lake {
                            declared_lakes.push((state.commit.0, l));
                        }
                    }
                    PUBLICATION => {
                        if k.len() != 40 {
                            return Err(corrupt("lake publication key"));
                        }
                        lakes.insert(crate::lake::lake_publication_root(&value)?);
                        recorded_lakes.push((int(&k[..8])?, value.clone()));
                    }
                    _ => {}
                }
                writer.row(t, k, &value)?;
            }
        }
        for (epoch, l) in declared_lakes {
            if !recorded_lakes
                .iter()
                .filter(|(e, _)| *e <= epoch)
                .map(|(_, v)| crate::lake::matches_publication(v, &l))
                .collect::<Result<Vec<_>>>()?
                .contains(&true)
            {
                return Err(corrupt("missing lake publication"));
            }
        }
        for epoch in schemas.into_iter().filter(|n| *n != 0) {
            let k = manifest::schema_key(source.branch.tenant, SchemaEpoch(epoch));
            for t in [SCHEMA, MODEL] {
                if let Some(raw) = instant
                    .get(self.table(t)?, &k)
                    .map_err(|e| backend("export schema", e))?
                {
                    writer.row(t, &epoch.to_be_bytes(), &raw)?;
                } else if t == SCHEMA {
                    return Err(corrupt("missing schema"));
                }
            }
        }
        for row in self.indexes.versions(&instant, &branch.scope) {
            let (epoch, change) = row?;
            let mut record = Vec::new();
            write_fact(&mut record, source.branch.tenant, &change.fact, change.kind)?;
            writer.row(FACT, &epoch.0.to_be_bytes(), &record)?;
        }
        let mut objects = Objects::new();
        let mut descriptors = Vec::new();
        let mut file_ids = BTreeSet::new();
        for lake in lakes {
            for (path, bytes) in self.lake_files(&lake)? {
                let id = digest(&bytes);
                writer.row(LAKE_TREE, &[lake.as_slice(), path.as_bytes()].concat(), &id)?;
                if file_ids.insert(id) {
                    writer.charge(bytes.len() as u64)?;
                    descriptors.push(descriptor(BundleObjectKind::LakeFile, id, bytes.len()));
                    objects.insert(id, bytes);
                }
            }
        }
        for id in segments {
            let segment = self.segments.open(id)?;
            ontobase_segment::verify(&segment).map_err(|e| backend("export graph segment", e))?;
            writer.charge(segment.contents.len() as u64)?;
            descriptors.push(descriptor(
                BundleObjectKind::Segment {
                    id,
                    node_count: segment.node_count,
                },
                digest(&segment.contents),
                segment.contents.len(),
            ));
        }
        // A second, source-scoped coverage record binds the six row streams,
        // including non-MVCC bridge cursors and complete rule-recovery data.
        // Repackaging a complete file directory cannot silently drop one row.
        let coverage: Vec<u8> = writer.groups.iter().flat_map(|v| digest(v)).collect();
        writer.row(CONFIG, b"component-coverage/1", &coverage)?;
        for (raw, kind) in writer.groups.into_iter().zip([
            BundleObjectKind::Dictionary,
            BundleObjectKind::Properties,
            BundleObjectKind::Bitemporal,
            BundleObjectKind::DeltaJournal,
            BundleObjectKind::ReasoningRecovery,
            BundleObjectKind::Ontology,
        ]) {
            let id = digest(&raw);
            descriptors.push(descriptor(kind, id, raw.len()));
            objects.insert(id, raw.into());
        }
        let references = descriptors.iter().map(|o| o.digest).collect();
        descriptors.push(BundleObject {
            kind: BundleObjectKind::Manifest,
            digest: [0; 32],
            length: 0,
            references,
        });
        let mut m = BundleManifest {
            source: source.clone(),
            rules,
            segment_checkpoint: snapshot.segment_checkpoint,
            root: [0; 32],
            objects: descriptors,
        };
        let root = m.root_contents(limits)?;
        m.root = digest(&root);
        let last = m
            .objects
            .last_mut()
            .ok_or_else(|| corrupt("missing root"))?;
        last.digest = m.root;
        last.length = root.len() as u64;
        objects.insert(m.root, root);
        validate_manifest(&m, limits)?;
        self.save_export_objects(source, &m, &objects, limits.max_chunk_bytes)?;
        Ok(m)
    }
}
fn descriptor(kind: BundleObjectKind, digest: Digest, len: usize) -> BundleObject {
    BundleObject {
        kind,
        digest,
        length: len as u64,
        references: vec![],
    }
}
struct ImageWriter {
    groups: [Vec<u8>; 6],
    limits: BundleLimits,
    used: u64,
}
impl ImageWriter {
    fn new(h: &[u8], limits: BundleLimits) -> Result<Self> {
        let groups = std::array::from_fn(|i| [h, &[i as u8 + 1]].concat());
        let mut w = Self {
            groups,
            limits,
            used: 0,
        };
        w.charge((h.len() as u64 + 1) * 6)?;
        Ok(w)
    }
    fn charge(&mut self, n: u64) -> Result<()> {
        self.used = self
            .used
            .checked_add(n)
            .filter(|n| *n <= self.limits.max_bytes)
            .ok_or_else(|| invalid("bundle bytes", "export exceeds byte limit"))?;
        Ok(())
    }
    fn row(&mut self, t: u8, key: &[u8], value: &[u8]) -> Result<()> {
        self.charge(9 + key.len() as u64 + value.len() as u64)?;
        let out = &mut self.groups[usize::from(table_group(t)?) - 1];
        out.push(t);
        frame(out, key)?;
        frame(out, value)
    }
}
